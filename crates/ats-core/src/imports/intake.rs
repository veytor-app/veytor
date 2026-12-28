//! The upload of an import file (migration importer spec §§6.1 and 7.9.1, ADR 0024 A4): the whole
//! file is validated, then stored under an orphan row, and then one transaction creates the batch,
//! queues its inspection and takes the object over from the orphan row.

use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::jobs::{self, ImportJob};
use super::reader::{self, FileError, Format, Overrides, ReadError};
use crate::ai::Clock;
use crate::db::DbError;
use crate::fast_apply::upload::{self, Staged, Upload, UploadError};
use crate::ids::{BusinessUnitId, ImportBatchId, OrganizationId, UserId};
use crate::repo::imports as store;
use crate::repo::{record_query, tenant_sql};
use crate::storage::{ContentKind, ObjectStore};
use crate::tenancy::TenantTx;

/// The most bytes of a file (§6.1).
pub const MAX_FILE_BYTES: usize = 25 * 1024 * 1024;
/// The batches of a unit that may be in a status that is not terminal (§7.3).
pub const MAX_OPEN_BATCHES: u64 = 10;
/// How long after its upload a batch expires (§7.8).
pub const BATCH_LIFETIME: SignedDuration = SignedDuration::from_hours(14 * 24);

const HOLD_ORPHAN: &str = "SELECT id FROM upload_orphans
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR UPDATE";

const REMOVE_ORPHAN: &str = "DELETE FROM upload_orphans
WHERE /*tenant*/organization_id = $1 AND id = $2";

/// Reads the whole file and refuses it when it breaks a file-level rule of §6.1. It does not
/// block on anything but the CPU, so the caller runs it off the async threads.
pub fn check_file(bytes: &[u8]) -> Result<Format, FileError> {
    let file = |error| match error {
        ReadError::File(error) => error,
        // A slice does not fail to be read.
        ReadError::Source(_) => FileError::Unreadable,
    };
    let dialect = reader::detect(bytes, Overrides::default()).map_err(file)?;
    reader::read(bytes, dialect, |_| {}).map_err(file)?;
    // The reader looks for binary content at the start only, and the store refuses it anywhere.
    if bytes.contains(&0) {
        return Err(FileError::Unreadable);
    }
    Ok(dialect.format)
}

/// Stores a checked file under an orphan row of the unit.
pub async fn stage(
    pool: &PgPool,
    store: &dyn ObjectStore,
    organization: OrganizationId,
    unit: BusinessUnitId,
    bytes: &[u8],
    format: Format,
    clock: &dyn Clock,
) -> Result<Staged, UploadError> {
    let upload = Upload {
        organization,
        business_unit_id: unit,
        bytes,
        kind: match format {
            Format::Csv => ContentKind::Csv,
            Format::Json => ContentKind::Json,
        },
    };
    upload::stage_in(pool, store, "imports", &upload, clock).await
}

/// What [`create`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Created {
    Created(ImportBatchId),
    /// The unit has [`MAX_OPEN_BATCHES`]. The object stays with its orphan row.
    Limit,
    /// The sweep took the orphan row first.
    Lost,
}

/// A staged file that becomes a batch.
pub struct NewImport<'a> {
    pub unit: BusinessUnitId,
    pub staged: &'a Staged,
    pub file_digest: [u8; 32],
    pub created_by: UserId,
    pub created_at: Timestamp,
}

/// Creates the batch in `inspecting`, queues `imports.inspect` and takes the object over from the
/// orphan row, all in the caller's transaction.
pub async fn create(tx: &mut TenantTx, new: &NewImport<'_>) -> Result<Created, DbError> {
    let organization = tx.organization_id().as_uuid();
    store::lock_uploads(tx, new.unit).await?;
    record_query(HOLD_ORPHAN);
    let held: Option<Uuid> = sqlx::query_scalar(&tenant_sql(HOLD_ORPHAN))
        .bind(organization)
        .bind(new.staged.orphan_id)
        .fetch_optional(tx.conn())
        .await?;
    if held.is_none() {
        return Ok(Created::Lost);
    }
    if store::open_count(tx, new.unit).await? >= MAX_OPEN_BATCHES {
        return Ok(Created::Limit);
    }
    let id = ImportBatchId::new();
    store::insert(
        tx,
        &store::NewBatch {
            id,
            business_unit_id: new.unit,
            object_key: new.staged.object_key.as_str(),
            size_bytes: new.staged.object.size_bytes,
            file_digest: &new.file_digest,
            created_by: new.created_by,
            created_at: new.created_at,
            expires_at: new
                .created_at
                .checked_add(BATCH_LIFETIME)
                .unwrap_or(Timestamp::MAX),
        },
    )
    .await?;
    jobs::enqueue_inspect(
        tx,
        ImportJob {
            organization_id: organization,
            batch_id: id.as_uuid(),
            revision: 0,
        },
    )
    .await?;
    record_query(REMOVE_ORPHAN);
    sqlx::query(&tenant_sql(REMOVE_ORPHAN))
        .bind(organization)
        .bind(new.staged.orphan_id)
        .execute(tx.conn())
        .await?;
    Ok(Created::Created(id))
}
