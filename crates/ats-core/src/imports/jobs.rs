//! The importer's jobs (ADR 0024 A1). Each one mints the tenant scope of its payload's
//! organization, so a batch of another organization is not found under row-level security, and
//! the job does nothing. A payload holds IDs and a revision only.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::model::{Batch, BatchColumn, BatchFailure, BatchStatus};
use super::reader::{self, Cell, Dialect, FileError, Overrides, ReadError};
use super::{finish, suggest};
use crate::country_packs::{CountryCode, CountryPackRegistry};
use crate::db::DbError;
use crate::ids::{ImportBatchId, OrganizationId};
use crate::repo::{business_units, imports as store};
use crate::storage::{ObjectKey, ObjectStore, StorageError};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// Underway queue that reads a new file's columns.
pub const INSPECT_QUEUE: &str = "imports.inspect";
/// Underway queue that computes a preview.
pub const DRY_RUN_QUEUE: &str = "imports.dry_run";
/// The job that ends batches that are due.
pub const SWEEP_JOB: &str = "imports.sweep";

/// How long a batch may wait for a job that does not exist before the sweep fails it.
pub const LOST_AFTER: SignedDuration = SignedDuration::from_mins(15);

const SAMPLES: usize = 5;
/// Characters of a sample. A sample shows what a column holds; the row keeps the value.
const SAMPLE_CHARS: usize = 200;

/// The payload of `imports.inspect` and `imports.dry_run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportJob {
    pub organization_id: Uuid,
    pub batch_id: Uuid,
    /// The mapping revision the job was queued for.
    pub revision: i32,
}

/// Why a job has to run again. Its text is fixed.
#[derive(Debug, thiserror::Error)]
pub enum Retry {
    #[error("the database failed")]
    Db(#[from] DbError),
    #[error("the object store failed")]
    Storage(#[from] StorageError),
    #[error("reading the file did not finish")]
    Read,
}

pub async fn enqueue_inspect(tx: &mut TenantTx, job: ImportJob) -> Result<(), DbError> {
    crate::talent::queue::enqueue(tx.conn(), INSPECT_QUEUE, &job, Duration::ZERO).await
}

pub async fn enqueue_dry_run(tx: &mut TenantTx, job: ImportJob) -> Result<(), DbError> {
    crate::talent::queue::enqueue(tx.conn(), DRY_RUN_QUEUE, &job, Duration::ZERO).await
}

/// The batch a job names, when it still has the status and revision that queued it.
async fn current(
    pool: &PgPool,
    job: ImportJob,
    status: BatchStatus,
) -> Result<Option<(TenantScope, Batch, CountryCode)>, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(job.organization_id));
    let id = ImportBatchId::from_uuid(job.batch_id);
    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    let Some(unit) = store::unit_of(&mut tx, id).await? else {
        return Ok(None);
    };
    let batch = store::get(&mut tx, unit, id)
        .await?
        .filter(|batch| batch.status == status && batch.mapping_revision == job.revision);
    let country = business_units::get(&mut tx, unit)
        .await?
        .and_then(|unit| CountryCode::parse(&unit.country_code));
    tx.commit().await?;
    Ok(match (batch, country) {
        (Some(batch), Some(country)) => Some((scope, batch, country)),
        _ => None,
    })
}

/// What the mapping page shows of a file.
struct Found {
    dialect: Dialect,
    rows: u64,
    columns: Vec<BatchColumn>,
    suggested: BTreeMap<super::Target, u32>,
}

fn inspect_file(
    bytes: &[u8],
    overrides: Overrides,
    country: CountryCode,
) -> Result<Found, ReadError> {
    let dialect = reader::detect(bytes, overrides)?;
    let mut rows = 0;
    let mut samples: Vec<Vec<String>> = Vec::new();
    let columns = reader::read(bytes, dialect, |record| {
        rows += 1;
        if samples.len() < record.cells.len() {
            samples.resize_with(record.cells.len(), Vec::new);
        }
        for (cell, samples) in record.cells.iter().zip(&mut samples) {
            if let Cell::Text(text) = cell
                && samples.len() < SAMPLES
                && !text.trim().is_empty()
            {
                samples.push(text.trim().chars().take(SAMPLE_CHARS).collect());
            }
        }
    })?;
    let suggested = suggest(&columns, CountryPackRegistry::for_country(country))
        .into_iter()
        .filter_map(|(target, column)| Some((target, u32::try_from(column).ok()?)))
        .collect();
    samples.resize_with(columns.len(), Vec::new);
    let columns = columns
        .into_iter()
        .zip(samples)
        .map(|(column, samples)| BatchColumn {
            label: column.label,
            path: column.path,
            samples,
        })
        .collect();
    Ok(Found {
        dialect,
        rows,
        columns,
        suggested,
    })
}

/// `imports.inspect` (§7.5): detects how to read the file, reads its columns and samples and
/// suggests a mapping. A file that the chosen parser refuses fails the batch.
pub async fn inspect(
    pool: &PgPool,
    objects: Arc<dyn ObjectStore>,
    job: ImportJob,
    now: Timestamp,
) -> Result<(), Retry> {
    let Some((scope, batch, country)) = current(pool, job, BatchStatus::Inspecting).await? else {
        return Ok(());
    };
    let Some(key) = batch.object_key.as_deref() else {
        return Ok(());
    };
    let key = ObjectKey::parse(key)
        .map_err(|_| DbError::Query("an import batch holds a malformed object key".into()))?;
    let content = objects.get(&key).await?;
    let overrides = batch
        .mapping
        .as_ref()
        .map_or_else(Overrides::default, |mapping| Overrides {
            format: mapping.format,
            encoding: mapping.encoding,
            delimiter: mapping.delimiter,
        });
    let found =
        tokio::task::spawn_blocking(move || inspect_file(&content.bytes, overrides, country))
            .await
            .map_err(|_| Retry::Read)?;

    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    match found {
        Ok(found) => {
            store::save_inspection(
                &mut tx,
                batch.business_unit_id,
                batch.id,
                job.revision,
                &store::Inspection {
                    format: found.dialect.format,
                    encoding: found.dialect.encoding,
                    delimiter: found.dialect.delimiter,
                    row_count: found.rows,
                    columns: &found.columns,
                    suggested_mapping: &found.suggested,
                },
                now,
            )
            .await?;
        }
        Err(error) => {
            let error = match error {
                ReadError::File(error) => error,
                ReadError::Source(_) => FileError::Unreadable,
            };
            let failure = Some(BatchFailure::File(error));
            finish(&mut tx, &batch, BatchStatus::Failed, failure, now).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// `imports.sweep` (§7.8, ADR 0024 A1): expires the batches that are due, and fails those whose
/// job was lost, so that a unit is never blocked. Returns how many it ended.
pub async fn sweep(pool: &PgPool, now: Timestamp) -> Result<u64, DbError> {
    let stale = now.checked_sub(LOST_AFTER).unwrap_or(Timestamp::MIN);
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let due = store::due(&mut tx, now, stale).await?;
    tx.commit().await?;
    let mut ended = 0;
    for due in due {
        let scope = TenantScope::new(OrganizationId::from_uuid(due.organization_id));
        let id = ImportBatchId::from_uuid(due.id);
        let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
        let Some(unit) = store::unit_of(&mut tx, id).await? else {
            continue;
        };
        let Some(batch) = store::get(&mut tx, unit, id).await? else {
            continue;
        };
        // A commit that reaches its expiry is a failed one (§7.8).
        let (to, failure) = if batch.expires_at <= now && batch.status != BatchStatus::Committing {
            (BatchStatus::Expired, None)
        } else {
            (BatchStatus::Failed, Some(BatchFailure::JobFailed))
        };
        if finish(&mut tx, &batch, to, failure, now).await? {
            ended += 1;
        }
        tx.commit().await?;
    }
    Ok(ended)
}
