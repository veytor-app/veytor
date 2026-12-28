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
use super::model::{Mapping, PreviewSummary, RowPlan};
use super::reader::{self, Cell, Dialect, FileError, Overrides, ReadError};
use super::{
    CheckedRow, Existing, RowInput, UnitRules, finish, load_unit_rules, plan, suggest, summarize,
    validate_row,
};
use crate::candidates::identity::DigestKeys;
use crate::country_packs::{CountryCode, CountryPackRegistry};
use crate::db::DbError;
use crate::identity::channel::CodeChannel;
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
    #[error("a candidate of the preview changed; it is computed again")]
    Changed,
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
        // The cells are shifted, so a sample could be a value of another column.
        if record.cell_count_mismatch {
            return;
        }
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

/// What the dry run needs besides the database and the job.
#[derive(Clone)]
pub struct DryRun {
    pub objects: Arc<dyn ObjectStore>,
    pub keys: DigestKeys,
    /// `None` while no channel sends codes to phones.
    pub code_channel: Option<Arc<dyn CodeChannel>>,
}

/// The planner's input from the file, outside the database.
struct Checked {
    rows: Vec<CheckedRow>,
    unit: UnitRules,
    mapping: Mapping,
}

fn check_rows(
    bytes: &[u8],
    dialect: Dialect,
    checked: &mut Checked,
    organization: OrganizationId,
    keys: &DigestKeys,
    now: Timestamp,
) -> Result<(), ReadError> {
    let digest = |kind: &str, value: &str| keys.tax_id_digest(organization, kind, value);
    let rules = checked.unit.plan_rules(&checked.mapping, now, &digest);
    let rows = &mut checked.rows;
    reader::read(bytes, dialect, |record| {
        rows.push(validate_row(
            RowInput {
                line: record.line,
                cells: &record.cells,
                cell_count_mismatch: record.cell_count_mismatch,
            },
            &rules,
        ));
    })?;
    Ok(())
}

fn plan_rows(
    checked: &Checked,
    existing: &Existing,
    organization: OrganizationId,
    keys: &DigestKeys,
    now: Timestamp,
) -> (Vec<RowPlan>, PreviewSummary) {
    let digest = |kind: &str, value: &str| keys.tax_id_digest(organization, kind, value);
    let rules = checked.unit.plan_rules(&checked.mapping, now, &digest);
    let plans = plan(&checked.rows, existing, &rules);
    let summary = summarize(&plans, existing, &rules);
    (plans, summary)
}

/// `imports.dry_run` (§7.4): validates and plans every row from one read snapshot, then replaces
/// the batch's rows and moves it to `previewed`. It writes nothing else and sends nothing.
pub async fn dry_run(
    pool: &PgPool,
    context: DryRun,
    job: ImportJob,
    now: Timestamp,
) -> Result<(), Retry> {
    let Some((scope, batch, _)) = current(pool, job, BatchStatus::Validating).await? else {
        return Ok(());
    };
    let (Some(key), Some(format), Some(mapping), Some(mapping_digest)) = (
        batch.object_key.as_deref(),
        batch.format,
        batch.mapping.clone(),
        batch.mapping_digest.clone(),
    ) else {
        return Ok(());
    };
    let key = ObjectKey::parse(key)
        .map_err(|_| DbError::Query("an import batch holds a malformed object key".into()))?;
    let dialect = Dialect {
        format,
        encoding: batch.encoding,
        delimiter: batch.delimiter,
    };
    let content = context.objects.get(&key).await?;
    let organization = scope.organization_id();
    let unit = batch.business_unit_id;
    let code_channel = context
        .code_channel
        .as_ref()
        .is_some_and(|channel| channel.is_configured(organization));

    let mut tx = TenantTx::begin_read_snapshot(pool, &scope).await?;
    let Some(rules) = load_unit_rules(&mut tx, unit, &mapping, code_channel).await? else {
        return Ok(());
    };
    let mut checked = Checked {
        rows: Vec::new(),
        unit: rules,
        mapping,
    };
    let keys = context.keys.clone();
    let (read, checked) = tokio::task::spawn_blocking(move || {
        let read = check_rows(
            &content.bytes,
            dialect,
            &mut checked,
            organization,
            &keys,
            now,
        );
        (read, checked)
    })
    .await
    .map_err(|_| Retry::Read)?;
    if let Err(error) = read {
        drop(tx);
        let error = match error {
            ReadError::File(error) => error,
            ReadError::Source(_) => FileError::Unreadable,
        };
        let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
        let failure = Some(BatchFailure::File(error));
        finish(&mut tx, &batch, BatchStatus::Failed, failure, now).await?;
        tx.commit().await?;
        return Ok(());
    }
    let existing = store::load_existing(
        &mut tx,
        unit,
        batch.id,
        &batch.file_digest,
        &mapping_digest,
        &checked.rows,
    )
    .await?;
    tx.commit().await?;
    let keys = context.keys;
    let (plans, summary) = tokio::task::spawn_blocking(move || {
        plan_rows(&checked, &existing, organization, &keys, now)
    })
    .await
    .map_err(|_| Retry::Read)?;

    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    if store::publish_preview(&mut tx, unit, batch.id, job.revision, &plans, &summary, now).await? {
        tx.commit().await?;
        return Ok(());
    }
    drop(tx);
    // Either the batch moved, and there is nothing to do, or a candidate was erased since the
    // plan read it.
    match current(pool, job, BatchStatus::Validating).await? {
        Some(_) => Err(Retry::Changed),
        None => Ok(()),
    }
}

/// `imports.sweep` (§7.8, ADR 0024 A1): expires the batches that are due, and fails those whose
/// job was lost, so that a unit is never blocked. Returns how many it ended. A batch that fails
/// to end does not stop the others; the first error is returned after them.
pub async fn sweep(pool: &PgPool, now: Timestamp) -> Result<u64, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let due = store::due(&mut tx, now, stale_since(now)).await?;
    tx.commit().await?;
    let mut ended = 0;
    let mut failed = None;
    for due in due {
        match end_if_due(pool, due.organization_id, due.id, now).await {
            Ok(true) => ended += 1,
            Ok(false) => {}
            Err(error) => {
                tracing::error!(batch_id = %due.id, "the sweep could not end an import batch");
                failed.get_or_insert(error);
            }
        }
    }
    failed.map_or(Ok(ended), Err)
}

/// A batch that waits for a job and has not changed since then may have lost it.
fn stale_since(now: Timestamp) -> Timestamp {
    now.checked_sub(LOST_AFTER).unwrap_or(Timestamp::MIN)
}

/// Ends one batch that [`sweep`] listed, if it is still due: it may have moved since, for
/// example to a new mapping revision with a job of its own.
pub async fn end_if_due(
    pool: &PgPool,
    organization_id: Uuid,
    batch_id: Uuid,
    now: Timestamp,
) -> Result<bool, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(organization_id));
    let id = ImportBatchId::from_uuid(batch_id);
    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    let Some(unit) = store::unit_of(&mut tx, id).await? else {
        return Ok(false);
    };
    let Some(batch) = store::get(&mut tx, unit, id).await? else {
        return Ok(false);
    };
    let expired = batch.expires_at <= now;
    let waits = matches!(
        batch.status,
        BatchStatus::Inspecting | BatchStatus::Validating | BatchStatus::Committing
    );
    if !(expired || waits && batch.updated_at <= stale_since(now)) {
        return Ok(false);
    }
    // A commit that reaches its expiry is a failed one (§7.8).
    let (to, failure) = if expired && batch.status != BatchStatus::Committing {
        (BatchStatus::Expired, None)
    } else {
        (BatchStatus::Failed, Some(BatchFailure::JobFailed))
    };
    let ended = finish(&mut tx, &batch, to, failure, now).await?;
    tx.commit().await?;
    Ok(ended)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_with_a_wrong_cell_count_is_counted_but_shows_no_sample() {
        // The rows are one cell short and one cell long, so their cells are shifted.
        let file = b"name,job\nAda,Dev\nOps\nBo,QA,extra\n";
        let country = CountryCode::parse("DE").unwrap();

        let found = inspect_file(file, Overrides::default(), country).unwrap();

        assert_eq!(found.rows, 3);
        let samples: Vec<_> = found.columns.iter().map(|c| c.samples.clone()).collect();
        assert_eq!(samples, [["Ada"], ["Dev"]]);
    }
}
