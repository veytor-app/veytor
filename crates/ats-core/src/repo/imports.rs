//! `import_batches`, `import_rows` and `import_batch_candidates` (migration importer spec §5),
//! through the caller's own tenant transaction. Every status change is conditional on the status and revision the caller
//! read, so two racing changes leave one winner. Every time comes from the caller's clock.
//!
//! Lock order (ADR 0024 A1): a transaction that also locks candidates locks them first and the
//! batch last.

mod existing;

pub use existing::load_existing;

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde_json::{Value, json};
use sqlx::types::Json;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{
    ApplicationId, BusinessUnitId, CandidateId, ImportBatchId, ImportRowId, JobId, UserId,
};
use crate::imports::Target;
use crate::imports::model::{
    Batch, BatchColumn, BatchStatus, CommitSummary, CommittedAction, KeyName, Mapping,
    PreviewSummary, Row, RowAction, RowError, RowOutcome, RowPlan, RowWarning, SkipReason, Summary,
};
use crate::imports::reader::{Delimiter, Encoding, Format};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::{SystemTx, TenantTx};

/// Rows written by one statement.
const ROWS_PER_STATEMENT: usize = 1_000;

#[derive(sqlx::FromRow)]
struct BatchRecord {
    id: Uuid,
    business_unit_id: Uuid,
    status: String,
    format: Option<String>,
    encoding: Option<String>,
    delimiter: Option<String>,
    object_key: Option<String>,
    size_bytes: Option<i64>,
    file_digest: Vec<u8>,
    mapping_digest: Option<Vec<u8>>,
    row_count: Option<i64>,
    processed_rows: i64,
    columns: Option<Json<Vec<BatchColumn>>>,
    suggested_mapping: Option<Json<BTreeMap<Target, u32>>>,
    mapping: Option<Json<Mapping>>,
    mapping_revision: i32,
    preview_revision: Option<i32>,
    summary: Json<Summary>,
    stop_requested_at: Option<i64>,
    failure_code: Option<String>,
    confirmation_version: Option<i32>,
    created_by: Uuid,
    committed_by: Option<Uuid>,
    created_at: i64,
    updated_at: i64,
    committed_at: Option<i64>,
    finished_at: Option<i64>,
    expires_at: i64,
    purged_at: Option<i64>,
}

fn unknown(what: &'static str) -> DbError {
    DbError::Query(format!("an import {what} holds an unknown value").into())
}

fn name<T: serde::de::DeserializeOwned>(text: String) -> Result<T, DbError> {
    serde_json::from_value(Value::String(text)).map_err(|_| unknown("name"))
}

fn count(value: i64) -> u64 {
    u64::try_from(value).unwrap_or_default()
}

impl TryFrom<BatchRecord> for Batch {
    type Error = DbError;

    fn try_from(r: BatchRecord) -> Result<Self, DbError> {
        Ok(Self {
            id: ImportBatchId::from_uuid(r.id),
            business_unit_id: BusinessUnitId::from_uuid(r.business_unit_id),
            status: BatchStatus::parse(&r.status).ok_or_else(|| unknown("status"))?,
            format: r.format.map(name::<Format>).transpose()?,
            encoding: r.encoding.map(name::<Encoding>).transpose()?,
            delimiter: r.delimiter.map(name::<Delimiter>).transpose()?,
            object_key: r.object_key,
            size_bytes: r.size_bytes.map(count),
            file_digest: r.file_digest,
            mapping_digest: r.mapping_digest,
            row_count: r.row_count.map(count),
            processed_rows: count(r.processed_rows),
            columns: r.columns.map(|json| json.0),
            suggested_mapping: r.suggested_mapping.map(|json| json.0),
            mapping: r.mapping.map(|json| json.0),
            mapping_revision: r.mapping_revision,
            preview_revision: r.preview_revision,
            summary: r.summary.0,
            stop_requested_at: r.stop_requested_at.map(from_micros),
            failure_code: r.failure_code,
            confirmation_version: r.confirmation_version,
            created_by: UserId::from_uuid(r.created_by),
            committed_by: r.committed_by.map(UserId::from_uuid),
            created_at: from_micros(r.created_at),
            updated_at: from_micros(r.updated_at),
            committed_at: r.committed_at.map(from_micros),
            finished_at: r.finished_at.map(from_micros),
            expires_at: from_micros(r.expires_at),
            purged_at: r.purged_at.map(from_micros),
        })
    }
}

macro_rules! batch_select {
    ($tail:literal) => {
        concat!(
            "SELECT id, business_unit_id, status, format, encoding, delimiter, object_key,
    size_bytes, file_digest, mapping_digest, row_count, processed_rows, columns,
    suggested_mapping, mapping, mapping_revision, preview_revision, summary,
    (extract(epoch FROM stop_requested_at) * 1000000)::bigint AS stop_requested_at,
    failure_code, confirmation_version, created_by, committed_by,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at,
    (extract(epoch FROM committed_at) * 1000000)::bigint AS committed_at,
    (extract(epoch FROM finished_at) * 1000000)::bigint AS finished_at,
    (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at,
    (extract(epoch FROM purged_at) * 1000000)::bigint AS purged_at
FROM import_batches
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 ",
            $tail
        )
    };
}

/// A batch as an upload creates it, in `inspecting`.
pub struct NewBatch<'a> {
    pub id: ImportBatchId,
    pub business_unit_id: BusinessUnitId,
    pub object_key: &'a str,
    pub size_bytes: u64,
    pub file_digest: &'a [u8],
    pub created_by: UserId,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

pub async fn insert(tx: &mut TenantTx, batch: &NewBatch<'_>) -> Result<(), DbError> {
    const INSERT: &str = "INSERT INTO import_batches
    (id, organization_id, business_unit_id, status, object_key, size_bytes, file_digest,
     created_by, created_at, updated_at, expires_at)
VALUES ($2, $1, $3, 'inspecting', $4, $5, $6, $7, to_timestamp($8::float8 / 1000000),
    to_timestamp($8::float8 / 1000000), to_timestamp($9::float8 / 1000000))";
    let organization = tx.organization_id().as_uuid();
    crate::repo::record_query(INSERT);
    sqlx::query(INSERT)
        .bind(organization)
        .bind(batch.id.as_uuid())
        .bind(batch.business_unit_id.as_uuid())
        .bind(batch.object_key)
        .bind(i64::try_from(batch.size_bytes).unwrap_or(i64::MAX))
        .bind(batch.file_digest)
        .bind(batch.created_by.as_uuid())
        .bind(micros(batch.created_at))
        .bind(micros(batch.expires_at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

async fn one(
    tx: &mut TenantTx,
    query: &'static str,
    unit: BusinessUnitId,
    id: ImportBatchId,
) -> Result<Option<Batch>, DbError> {
    let organization = tx.organization_id().as_uuid();
    sqlx::query_as::<_, BatchRecord>(&tenant_sql(query))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .map(Batch::try_from)
        .transpose()
}

pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ImportBatchId,
) -> Result<Option<Batch>, DbError> {
    one(tx, batch_select!("AND id = $3"), unit, id).await
}

/// The business unit of a batch of the transaction's organization, for a job whose payload
/// names only the batch.
pub async fn unit_of(
    tx: &mut TenantTx,
    id: ImportBatchId,
) -> Result<Option<BusinessUnitId>, DbError> {
    const UNIT: &str = "SELECT business_unit_id FROM import_batches
WHERE /*tenant*/organization_id = $1 AND id = $2";
    let organization = tx.organization_id().as_uuid();
    let unit: Option<Uuid> = sqlx::query_scalar(&tenant_sql(UNIT))
        .bind(organization)
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    Ok(unit.map(BusinessUnitId::from_uuid))
}

/// Locks a candidate that a row of a commit names, `FOR UPDATE` when the row writes it and
/// `FOR KEY SHARE` when it only names it: an erasure waits for both. `false` for a candidate
/// that is erased or gone (ADR 0024 A1).
pub(crate) async fn lock_named_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    for_update: bool,
) -> Result<bool, DbError> {
    const UPDATE: &str = "SELECT anonymized_at IS NULL FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 FOR UPDATE";
    const SHARE: &str = "SELECT anonymized_at IS NULL FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 FOR KEY SHARE";
    let organization = tx.organization_id().as_uuid();
    let live: Option<bool> =
        sqlx::query_scalar(&tenant_sql(if for_update { UPDATE } else { SHARE }))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .fetch_optional(tx.conn())
            .await?;
    Ok(live == Some(true))
}

/// The batch of the unit that is committing: at most one (§7.6).
pub async fn committing(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
) -> Result<Option<ImportBatchId>, DbError> {
    const COMMITTING: &str = "SELECT id FROM import_batches
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND status = 'committing'";
    let organization = tx.organization_id().as_uuid();
    let id: Option<Uuid> = sqlx::query_scalar(&tenant_sql(COMMITTING))
        .bind(organization)
        .bind(unit.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    Ok(id.map(ImportBatchId::from_uuid))
}

/// Makes a second upload of the unit wait, so that two of them count the open batches one after
/// the other. Held until the transaction ends.
pub async fn lock_uploads(tx: &mut TenantTx, unit: BusinessUnitId) -> Result<(), DbError> {
    const LOCK: &str =
        "SELECT pg_advisory_xact_lock(hashtextextended('import_upload:' || $1::text, 0))";
    sqlx::query(LOCK)
        .bind(unit.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// A batch the sweep has to end.
#[derive(Debug, Clone, Copy, sqlx::FromRow)]
pub(crate) struct Due {
    pub organization_id: Uuid,
    pub id: Uuid,
}

/// The batches of every organization that are past `expires_at`, and those that wait for a job
/// which no longer exists and have not changed since `stale` (ADR 0024 A1).
pub(crate) async fn due(
    tx: &mut SystemTx,
    now: Timestamp,
    stale: Timestamp,
) -> Result<Vec<Due>, DbError> {
    const DUE: &str = "SELECT b.organization_id, b.id FROM import_batches b
WHERE b.status IN ('inspecting', 'needs_mapping', 'validating', 'previewed', 'committing')
    AND (b.expires_at <= to_timestamp($1::float8 / 1000000)
        OR (b.status IN ('inspecting', 'validating', 'committing')
            AND b.updated_at <= to_timestamp($2::float8 / 1000000)
            AND NOT EXISTS (SELECT 1 FROM underway.task t
                WHERE t.task_queue_name IN ('imports.inspect', 'imports.dry_run', 'imports.commit')
                    AND t.state IN ('pending', 'in_progress')
                    AND t.input -> 'step_input' ->> 'batch_id' = b.id::text)))
ORDER BY b.id";
    Ok(sqlx::query_as(DUE)
        .bind(micros(now))
        .bind(micros(stale))
        .fetch_all(tx.conn())
        .await?)
}

/// [`get`] under the batch lock, which a transaction takes after any candidate lock.
pub async fn lock(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ImportBatchId,
) -> Result<Option<Batch>, DbError> {
    one(tx, batch_select!("AND id = $3 FOR NO KEY UPDATE"), unit, id).await
}

/// The unit's batches, newest first, after the `(created_at, id)` of the previous page.
pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    after: Option<(Timestamp, ImportBatchId)>,
    limit: u32,
) -> Result<Vec<Batch>, DbError> {
    const LIST: &str = batch_select!(
        "AND ($3::bigint IS NULL
    OR (created_at, id) < (to_timestamp($3::float8 / 1000000), $4))
ORDER BY created_at DESC, id DESC LIMIT $5"
    );
    let organization = tx.organization_id().as_uuid();
    sqlx::query_as::<_, BatchRecord>(&tenant_sql(LIST))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(after.map(|(at, _)| micros(at)))
        .bind(after.map(|(_, id)| id.as_uuid()))
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?
        .into_iter()
        .map(Batch::try_from)
        .collect()
}

/// How many batches of the unit are not terminal (the `409 import-limit` of §7.3).
pub async fn open_count(tx: &mut TenantTx, unit: BusinessUnitId) -> Result<u64, DbError> {
    const COUNT: &str = "SELECT count(*) FROM import_batches
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
    AND status IN ('inspecting', 'needs_mapping', 'validating', 'previewed', 'committing')";
    let organization = tx.organization_id().as_uuid();
    let open: i64 = sqlx::query_scalar(&tenant_sql(COUNT))
        .bind(organization)
        .bind(unit.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    Ok(count(open))
}

/// What inspection found (§7.5).
pub struct Inspection<'a> {
    pub format: Format,
    pub encoding: Option<Encoding>,
    pub delimiter: Option<Delimiter>,
    pub row_count: u64,
    pub columns: &'a [BatchColumn],
    pub suggested_mapping: &'a BTreeMap<Target, u32>,
}

/// `inspecting` to `needs_mapping`, for the revision that queued the inspection.
pub async fn save_inspection(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ImportBatchId,
    mapping_revision: i32,
    found: &Inspection<'_>,
    now: Timestamp,
) -> Result<bool, DbError> {
    const SAVE: &str = "UPDATE import_batches
SET status = 'needs_mapping', format = $5, encoding = $6, delimiter = $7, row_count = $8,
    columns = $9, suggested_mapping = $10, updated_at = to_timestamp($11::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND status = 'inspecting' AND mapping_revision = $4";
    let organization = tx.organization_id().as_uuid();
    let done = sqlx::query(&tenant_sql(SAVE))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(mapping_revision)
        .bind(match found.format {
            Format::Csv => "csv",
            Format::Json => "json",
        })
        .bind(found.encoding.map(|encoding| match encoding {
            Encoding::Utf8 => "utf-8",
            Encoding::Windows1252 => "windows-1252",
        }))
        .bind(found.delimiter.map(Delimiter::as_str))
        .bind(i64::try_from(found.row_count).unwrap_or(i64::MAX))
        .bind(Json(found.columns))
        .bind(Json(found.suggested_mapping))
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Stores a mapping as revision `expected_revision + 1` of a batch that is not yet committing.
/// `reinspect` is set for a parser override, which returns the batch to `inspecting`; otherwise
/// it moves to `validating`.
#[allow(clippy::too_many_arguments)]
pub async fn save_mapping(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ImportBatchId,
    expected_revision: i32,
    mapping: &Mapping,
    digest: &[u8],
    reinspect: bool,
    now: Timestamp,
) -> Result<bool, DbError> {
    const SAVE: &str = "UPDATE import_batches
SET status = CASE WHEN $7 THEN 'inspecting' ELSE 'validating' END,
    mapping = $5, mapping_digest = $6, mapping_revision = mapping_revision + 1,
    updated_at = to_timestamp($8::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND status IN ('needs_mapping', 'validating', 'previewed') AND mapping_revision = $4";
    let organization = tx.organization_id().as_uuid();
    let done = sqlx::query(&tenant_sql(SAVE))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(expected_revision)
        .bind(Json(mapping))
        .bind(digest)
        .bind(reinspect)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Replaces the batch's rows with the plan and moves it from `validating` to `previewed`. It
/// writes nothing and returns `false` when the batch moved, or when a candidate the plan names
/// was erased since the plan read it. It takes the candidate locks first and the batch lock
/// after them, the order of an erasure.
pub async fn publish_preview(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ImportBatchId,
    mapping_revision: i32,
    plan: &[RowPlan],
    summary: &PreviewSummary,
    now: Timestamp,
) -> Result<bool, DbError> {
    const CANDIDATES: &str = "SELECT anonymized_at IS NULL FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)
ORDER BY id FOR KEY SHARE";
    const PUBLISH: &str = "UPDATE import_batches
SET status = 'previewed', preview_revision = $4, summary = $5,
    updated_at = to_timestamp($6::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND status = 'validating' AND mapping_revision = $4";
    const DELETE: &str = "DELETE FROM import_rows
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND batch_id = $3";
    const INSERT: &str = "INSERT INTO import_rows
    (id, organization_id, business_unit_id, batch_id, line, \"values\", preview_action,
     preview_errors, preview_warnings, matched_on, skip_reason, target_candidate_id,
     target_line)
SELECT r.id, o.organization_id, o.business_unit_id, o.id, r.line, r.\"values\",
    r.preview_action, r.preview_errors, r.preview_warnings,
    ARRAY(SELECT jsonb_array_elements_text(r.matched_on)), r.skip_reason,
    r.target_candidate_id, r.target_line
FROM import_batches o
CROSS JOIN jsonb_to_recordset($4) AS r(id uuid, line bigint, \"values\" jsonb,
    preview_action text, preview_errors jsonb, preview_warnings jsonb, matched_on jsonb,
    skip_reason text, target_candidate_id uuid, target_line bigint)
WHERE /*tenant*/o.organization_id = $1 AND o.business_unit_id = $2 AND o.id = $3";
    let organization = tx.organization_id().as_uuid();
    let mut named: Vec<Uuid> = plan.iter().flat_map(RowPlan::candidate_ids).collect();
    named.sort_unstable();
    named.dedup();
    let live: Vec<bool> = sqlx::query_scalar(&tenant_sql(CANDIDATES))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(&named)
        .fetch_all(tx.conn())
        .await?;
    if live.len() != named.len() || live.contains(&false) {
        return Ok(false);
    }
    let summary = Summary {
        preview: Some(summary.clone()),
        commit: None,
    };
    let published = sqlx::query(&tenant_sql(PUBLISH))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(mapping_revision)
        .bind(Json(summary))
        .bind(micros(now))
        .execute(tx.conn())
        .await?
        .rows_affected()
        == 1;
    if !published {
        return Ok(false);
    }
    sqlx::query(&tenant_sql(DELETE))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .execute(tx.conn())
        .await?;
    for chunk in plan.chunks(ROWS_PER_STATEMENT) {
        let rows: Vec<Value> = chunk
            .iter()
            .map(|row| {
                json!({
                    "id": ImportRowId::new(),
                    "line": row.line,
                    "values": row.values,
                    "preview_action": row.action,
                    "preview_errors": row.errors,
                    "preview_warnings": row.warnings,
                    "matched_on": row.matched_on,
                    "skip_reason": row.skip_reason,
                    "target_candidate_id": row.target_candidate_id,
                    "target_line": row.target_line,
                })
            })
            .collect();
        sqlx::query(&tenant_sql(INSERT))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(id.as_uuid())
            .bind(Value::Array(rows))
            .execute(tx.conn())
            .await?;
    }
    unlink(tx, unit, id).await?;
    link(tx, unit, id, &named).await?;
    Ok(true)
}

/// Records that rows of the batch name `candidates`.
async fn link(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ImportBatchId,
    candidates: &[Uuid],
) -> Result<(), DbError> {
    const LINK: &str = "INSERT INTO import_batch_candidates
    (organization_id, business_unit_id, candidate_id, batch_id)
SELECT b.organization_id, b.business_unit_id, c.candidate_id, b.id
FROM import_batches b CROSS JOIN unnest($4::uuid[]) AS c(candidate_id)
WHERE /*tenant*/b.organization_id = $1 AND b.business_unit_id = $2 AND b.id = $3
ON CONFLICT DO NOTHING";
    if candidates.is_empty() {
        return Ok(());
    }
    let organization = tx.organization_id().as_uuid();
    sqlx::query(&tenant_sql(LINK))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(candidates)
        .execute(tx.conn())
        .await?;
    Ok(())
}

async fn unlink(tx: &mut TenantTx, unit: BusinessUnitId, id: ImportBatchId) -> Result<(), DbError> {
    const UNLINK: &str = "DELETE FROM import_batch_candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND batch_id = $3";
    let organization = tx.organization_id().as_uuid();
    sqlx::query(&tenant_sql(UNLINK))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// What [`start_commit`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitStart {
    Started,
    /// The batch is not `previewed` at that revision.
    Stale,
    /// Another batch of the unit is committing. The transaction must be rolled back.
    InProgress,
}

/// `previewed` to `committing`, when the preview is the current one.
pub async fn start_commit(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ImportBatchId,
    preview_revision: i32,
    by: UserId,
    confirmation_version: i32,
    now: Timestamp,
) -> Result<CommitStart, DbError> {
    const START: &str = "UPDATE import_batches
SET status = 'committing', committed_by = $5, confirmation_version = $6,
    committed_at = to_timestamp($7::float8 / 1000000),
    updated_at = to_timestamp($7::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND status = 'previewed' AND preview_revision = $4 AND mapping_revision = $4";
    let organization = tx.organization_id().as_uuid();
    let done = sqlx::query(&tenant_sql(START))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(preview_revision)
        .bind(by.as_uuid())
        .bind(confirmation_version)
        .bind(micros(now))
        .execute(tx.conn())
        .await;
    match done {
        Ok(done) if done.rows_affected() == 1 => Ok(CommitStart::Started),
        Ok(_) => Ok(CommitStart::Stale),
        Err(sqlx::Error::Database(error))
            if error.constraint() == Some("import_batches_one_commit_per_unit") =>
        {
            Ok(CommitStart::InProgress)
        }
        Err(error) => Err(error.into()),
    }
}

/// Asks a committing batch to stop after the current row.
pub async fn request_stop(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ImportBatchId,
    now: Timestamp,
) -> Result<bool, DbError> {
    const STOP: &str = "UPDATE import_batches
SET stop_requested_at = COALESCE(stop_requested_at, to_timestamp($4::float8 / 1000000)),
    updated_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND status = 'committing'";
    let organization = tx.organization_id().as_uuid();
    let done = sqlx::query(&tenant_sql(STOP))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Ends the batch `expected` describes and deletes the file content of it and of its rows
/// (§7.8). Only [`crate::imports::finish`] and the erasure call it, under the batch lock.
pub(crate) async fn close(
    tx: &mut TenantTx,
    expected: &Batch,
    to: BatchStatus,
    failure_code: Option<&str>,
    commit: Option<CommitSummary>,
    now: Timestamp,
) -> Result<bool, DbError> {
    const CLOSE: &str = "UPDATE import_batches
SET status = $6, failure_code = $7,
    summary = CASE WHEN $8::jsonb IS NULL THEN summary
        ELSE summary || jsonb_build_object('commit', $8::jsonb) END,
    object_key = NULL, size_bytes = NULL, format = NULL, encoding = NULL, delimiter = NULL,
    columns = NULL, suggested_mapping = NULL, mapping = NULL,
    finished_at = to_timestamp($9::float8 / 1000000),
    updated_at = to_timestamp($9::float8 / 1000000),
    purged_at = to_timestamp($9::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND status = $4 AND mapping_revision = $5";
    const PURGE: &str = "UPDATE import_rows SET \"values\" = NULL
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND batch_id = $3
    AND \"values\" IS NOT NULL";
    let organization = tx.organization_id().as_uuid();
    let unit = expected.business_unit_id.as_uuid();
    let closed = sqlx::query(&tenant_sql(CLOSE))
        .bind(organization)
        .bind(unit)
        .bind(expected.id.as_uuid())
        .bind(expected.status.as_str())
        .bind(expected.mapping_revision)
        .bind(to.as_str())
        .bind(failure_code)
        .bind(commit.map(Json))
        .bind(micros(now))
        .execute(tx.conn())
        .await?
        .rows_affected()
        == 1;
    if closed {
        sqlx::query(&tenant_sql(PURGE))
            .bind(organization)
            .bind(unit)
            .bind(expected.id.as_uuid())
            .execute(tx.conn())
            .await?;
        unlink(tx, expected.business_unit_id, expected.id).await?;
    }
    Ok(closed)
}

/// The commit counts of the batch's rows so far (§7.7).
pub async fn commit_summary(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ImportBatchId,
) -> Result<CommitSummary, DbError> {
    const COUNTS: &str = "SELECT
    count(*) FILTER (WHERE committed_action = 'created'),
    count(*) FILTER (WHERE committed_action = 'merged'),
    count(*) FILTER (WHERE committed_action = 'skipped'),
    count(*) FILTER (WHERE committed_action = 'error'),
    COALESCE(sum(applications_added), 0)::bigint,
    COALESCE(sum(keys_added), 0)::bigint
FROM import_rows
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND batch_id = $3";
    let organization = tx.organization_id().as_uuid();
    let (created, merged, skipped, error, applications, keys_added): (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = sqlx::query_as(&tenant_sql(COUNTS))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    Ok(CommitSummary {
        created: count(created),
        merged: count(merged),
        skipped: count(skipped),
        error: count(error),
        applications: count(applications),
        keys_added: count(keys_added),
    })
}

#[derive(sqlx::FromRow)]
struct RowRecord {
    id: Uuid,
    line: i64,
    values: Option<Value>,
    preview_action: String,
    preview_errors: Json<Vec<RowError>>,
    preview_warnings: Json<Vec<RowWarning>>,
    matched_on: Vec<String>,
    skip_reason: Option<String>,
    target_candidate_id: Option<Uuid>,
    target_line: Option<i64>,
    committed_action: Option<String>,
    committed_errors: Json<Vec<RowError>>,
    committed_warnings: Json<Vec<RowWarning>>,
    candidate_id: Option<Uuid>,
    application_id: Option<Uuid>,
    job_id: Option<Uuid>,
}

impl TryFrom<RowRecord> for Row {
    type Error = DbError;

    fn try_from(r: RowRecord) -> Result<Self, DbError> {
        Ok(Self {
            id: ImportRowId::from_uuid(r.id),
            line: count(r.line),
            values: r
                .values
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| unknown("row"))?,
            preview_action: RowAction::parse(&r.preview_action).ok_or_else(|| unknown("action"))?,
            preview_errors: r.preview_errors.0,
            preview_warnings: r.preview_warnings.0,
            matched_on: r
                .matched_on
                .into_iter()
                .map(name::<KeyName>)
                .collect::<Result<_, _>>()?,
            skip_reason: r.skip_reason.map(name::<SkipReason>).transpose()?,
            target_candidate_id: r.target_candidate_id.map(CandidateId::from_uuid),
            target_line: r.target_line.map(count),
            committed_action: r
                .committed_action
                .map(name::<CommittedAction>)
                .transpose()?,
            committed_errors: r.committed_errors.0,
            committed_warnings: r.committed_warnings.0,
            candidate_id: r.candidate_id.map(CandidateId::from_uuid),
            application_id: r.application_id.map(ApplicationId::from_uuid),
            job_id: r.job_id.map(JobId::from_uuid),
        })
    }
}

/// Which rows of a preview to list (§7.4).
#[derive(Debug, Clone, Copy, Default)]
pub struct RowFilter {
    pub action: Option<RowAction>,
    pub has_warnings: bool,
    pub changed_since_preview: bool,
    /// Only rows without a commit outcome, which is what a commit run takes (ADR 0024 A1).
    pub pending: bool,
}

/// The batch's rows by line, after `after_line`.
pub async fn rows(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ImportBatchId,
    filter: RowFilter,
    after_line: u64,
    limit: u32,
) -> Result<Vec<Row>, DbError> {
    const ROWS: &str = "SELECT id, line, \"values\", preview_action, preview_errors,
    preview_warnings, matched_on, skip_reason, target_candidate_id, target_line,
    committed_action, committed_errors, committed_warnings, candidate_id, application_id,
    (SELECT a.job_id FROM applications a
        WHERE a.organization_id = $1 AND a.business_unit_id = $2
            AND a.id = import_rows.application_id) AS job_id
FROM import_rows
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND batch_id = $3 AND line > $4
    AND ($5::text IS NULL OR preview_action = $5)
    AND (NOT $6 OR preview_warnings <> '[]' OR committed_warnings <> '[]')
    AND (NOT $7 OR committed_errors @> '[{\"code\": \"row.preview_changed\"}]')
    AND (NOT $8 OR committed_action IS NULL)
ORDER BY line LIMIT $9";
    let organization = tx.organization_id().as_uuid();
    sqlx::query_as::<_, RowRecord>(&tenant_sql(ROWS))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(i64::try_from(after_line).unwrap_or(i64::MAX))
        .bind(filter.action.map(RowAction::as_str))
        .bind(filter.has_warnings)
        .bind(filter.changed_since_preview)
        .bind(filter.pending)
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?
        .into_iter()
        .map(Row::try_from)
        .collect()
}

/// Claims a row with its commit outcome and counts it (ADR 0024 A1). `false` means another
/// delivery wrote the row, and the caller rolls its transaction back. The caller holds the
/// lock of every candidate the outcome names and, after those, the batch lock.
pub async fn record_outcome(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ImportBatchId,
    row: &Row,
    outcome: &RowOutcome,
) -> Result<bool, DbError> {
    // The claim names the whole unique key of the row. A batch without statistics is otherwise
    // planned on the key's prefix, and every claim then reads every row of the batch.
    const CLAIM: &str = "UPDATE import_rows
SET committed_action = $5, committed_errors = $6, committed_warnings = $7, candidate_id = $8,
    application_id = $9, applications_added = $10, keys_added = $11
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND batch_id = $3 AND line = $4
    AND committed_action IS NULL";
    const COUNT: &str = "UPDATE import_batches SET processed_rows = processed_rows + 1
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
    let organization = tx.organization_id().as_uuid();
    let claimed = sqlx::query(&tenant_sql(CLAIM))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(i64::try_from(row.line).unwrap_or(i64::MAX))
        .bind(outcome.action.as_str())
        .bind(Json(&outcome.errors))
        .bind(Json(&outcome.warnings))
        .bind(outcome.candidate_id.map(CandidateId::as_uuid))
        .bind(outcome.application_id.map(ApplicationId::as_uuid))
        .bind(i32::try_from(outcome.applications_added).unwrap_or(i32::MAX))
        .bind(i32::try_from(outcome.keys_added).unwrap_or(i32::MAX))
        .execute(tx.conn())
        .await?
        .rows_affected()
        == 1;
    if claimed {
        sqlx::query(&tenant_sql(COUNT))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(id.as_uuid())
            .execute(tx.conn())
            .await?;
        link(tx, unit, id, &outcome.candidate_ids()).await?;
    }
    Ok(claimed)
}

/// Locks every batch of the unit that still holds content and has a row naming `candidate`, in
/// ascending ID order (ADR 0024 A1).
pub(crate) async fn lock_naming(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Vec<ImportBatchId>, DbError> {
    const LOCK: &str = "SELECT b.id FROM import_batches b
WHERE /*tenant*/b.organization_id = $1 AND b.business_unit_id = $2 AND b.purged_at IS NULL
    AND b.id IN (SELECT l.batch_id FROM import_batch_candidates l
        WHERE l.organization_id = $1 AND l.business_unit_id = $2 AND l.candidate_id = $3)
ORDER BY b.id FOR NO KEY UPDATE";
    let organization = tx.organization_id().as_uuid();
    let ids: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(LOCK))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    Ok(ids.into_iter().map(ImportBatchId::from_uuid).collect())
}

/// The retained values of the rows that created or joined `candidate`, or would join it.
pub(crate) async fn values_of(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Vec<(Uuid, i64, Value)>, DbError> {
    const VALUES: &str = "SELECT batch_id, line, \"values\" FROM import_rows
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
    AND batch_id IN (SELECT l.batch_id FROM import_batch_candidates l
        WHERE l.organization_id = $1 AND l.business_unit_id = $2 AND l.candidate_id = $3)
    AND \"values\" IS NOT NULL
    AND (candidate_id = $3 OR target_candidate_id = $3)
ORDER BY batch_id, line";
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(VALUES))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?)
}
