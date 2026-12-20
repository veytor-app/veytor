//! The privacy request register. Each query uses the transaction's organization. A request
//! addressed through the portal also has to match the principal's unit and candidate.

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{AiAuditEntryId, BusinessUnitId, CandidateId, UserId};
use crate::privacy::requests::{
    PrivacyRequest, RequestKind, RequestStatus, RequestedBy, Resolution,
};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

macro_rules! columns {
    () => {
        "id, business_unit_id, candidate_id, kind, status, ai_audit_entry_id, message, resolution,
         response, resolved_by, requested_by,
         (extract(epoch FROM due_at) * 1000000)::bigint AS due_at,
         (extract(epoch FROM execute_after) * 1000000)::bigint AS execute_after,
         (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
         (extract(epoch FROM completed_at) * 1000000)::bigint AS completed_at"
    };
}

const LIST: &str = concat!(
    "SELECT ", columns!(),
    " FROM privacy_requests
      WHERE /*tenant*/organization_id = $1
        AND ($2::uuid IS NULL OR business_unit_id = $2)
        AND ($3::uuid IS NULL OR candidate_id = $3)
        AND ($4::text IS NULL OR status = $4)
        AND ($5::text IS NULL OR kind = $5)
        AND ($7::boolean IS NULL OR $7 =
             (status IN ('open', 'scheduled') AND due_at < to_timestamp($6::float8 / 1000000)))
      ORDER BY (status IN ('open', 'scheduled') AND due_at < to_timestamp($6::float8 / 1000000)) DESC,
               created_at DESC, id DESC"
);

const FIND: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM privacy_requests
      WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
        AND ($4::uuid IS NULL OR candidate_id = $4)"
);

const INSERT: &str = "INSERT INTO privacy_requests (
    organization_id, business_unit_id, candidate_id, id, kind, status, ai_audit_entry_id,
    message, resolution, response, resolved_by, requested_by, created_at, due_at, completed_at,
    execute_after, client_request_id
) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
    to_timestamp($13::float8 / 1000000), to_timestamp($14::float8 / 1000000),
    to_timestamp($15::float8 / 1000000), to_timestamp($16::float8 / 1000000), $17)";

const FIND_BY_KEY: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM privacy_requests
      WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
        AND client_request_id = $4"
);

const EVALUATION_EXISTS: &str = "SELECT EXISTS (
    SELECT 1 FROM ai_scoring_audit_logs
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
      AND id = $4
)";

const RESOLVE: &str = concat!(
    "UPDATE privacy_requests
     SET status = 'completed', resolution = $4, response = $5, resolved_by = $6,
         completed_at = to_timestamp($7::float8 / 1000000)
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
       AND status = 'open' AND kind IN ('human_review', 'dispute')
     RETURNING ",
    columns!()
);

fn read(row: PgRow) -> Result<PrivacyRequest, DbError> {
    fn closed<T>(value: &str, parse: impl FnOnce(&str) -> Option<T>) -> Result<T, DbError> {
        parse(value).ok_or_else(|| DbError::Query("unknown privacy request value".into()))
    }

    Ok(PrivacyRequest {
        id: row.try_get("id")?,
        business_unit_id: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
        candidate_id: CandidateId::from_uuid(row.try_get("candidate_id")?),
        kind: closed(row.try_get("kind")?, RequestKind::parse)?,
        status: closed(row.try_get("status")?, RequestStatus::parse)?,
        ai_audit_entry_id: row
            .try_get::<Option<Uuid>, _>("ai_audit_entry_id")?
            .map(AiAuditEntryId::from_uuid),
        message: row.try_get("message")?,
        resolution: row
            .try_get::<Option<&str>, _>("resolution")?
            .map(|value| closed(value, Resolution::parse))
            .transpose()?,
        response: row.try_get("response")?,
        resolved_by: row
            .try_get::<Option<Uuid>, _>("resolved_by")?
            .map(UserId::from_uuid),
        requested_by: closed(row.try_get("requested_by")?, RequestedBy::parse)?,
        due_at: from_micros(row.try_get("due_at")?),
        execute_after: row
            .try_get::<Option<i64>, _>("execute_after")?
            .map(from_micros),
        created_at: from_micros(row.try_get("created_at")?),
        completed_at: row
            .try_get::<Option<i64>, _>("completed_at")?
            .map(from_micros),
    })
}

#[derive(Default)]
pub struct Filter {
    pub unit: Option<BusinessUnitId>,
    pub candidate: Option<CandidateId>,
    pub status: Option<RequestStatus>,
    pub kind: Option<RequestKind>,
    pub overdue: Option<bool>,
}

pub async fn list(
    tx: &mut TenantTx,
    filter: Filter,
    now: Timestamp,
) -> Result<Vec<PrivacyRequest>, DbError> {
    let rows = sqlx::query(&tenant_sql(LIST))
        .bind(tx.organization_id().as_uuid())
        .bind(filter.unit.map(BusinessUnitId::as_uuid))
        .bind(filter.candidate.map(CandidateId::as_uuid))
        .bind(filter.status.map(RequestStatus::as_str))
        .bind(filter.kind.map(RequestKind::as_str))
        .bind(micros(now))
        .bind(filter.overdue)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read).collect()
}

pub async fn find(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
    candidate: Option<CandidateId>,
) -> Result<Option<PrivacyRequest>, DbError> {
    sqlx::query(&tenant_sql(FIND))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .bind(candidate.map(CandidateId::as_uuid))
        .fetch_optional(tx.conn())
        .await?
        .map(read)
        .transpose()
}

pub async fn insert(tx: &mut TenantTx, request: &PrivacyRequest) -> Result<(), DbError> {
    insert_keyed(tx, request, None).await
}

/// The candidate's request stored under `key`, if any. Keys are scoped to the candidate.
pub async fn find_by_key(
    tx: &mut TenantTx,
    business_unit_id: BusinessUnitId,
    candidate_id: CandidateId,
    key: Uuid,
) -> Result<Option<PrivacyRequest>, DbError> {
    super::record_query(FIND_BY_KEY);
    sqlx::query(FIND_BY_KEY)
        .bind(tx.organization_id().as_uuid())
        .bind(business_unit_id.as_uuid())
        .bind(candidate_id.as_uuid())
        .bind(key)
        .fetch_optional(tx.conn())
        .await?
        .map(read)
        .transpose()
}

/// Inserts the request, recording the client's idempotency `key` when there is one. The caller
/// holds the candidate lock and has checked [`find_by_key`], so the key's unique index is a
/// backstop, not the mechanism.
pub async fn insert_keyed(
    tx: &mut TenantTx,
    request: &PrivacyRequest,
    key: Option<Uuid>,
) -> Result<(), DbError> {
    super::record_query(INSERT);
    sqlx::query(INSERT)
        .bind(tx.organization_id().as_uuid())
        .bind(request.business_unit_id.as_uuid())
        .bind(request.candidate_id.as_uuid())
        .bind(request.id)
        .bind(request.kind.as_str())
        .bind(request.status.as_str())
        .bind(request.ai_audit_entry_id.map(AiAuditEntryId::as_uuid))
        .bind(request.message.as_deref())
        .bind(request.resolution.map(Resolution::as_str))
        .bind(request.response.as_deref())
        .bind(request.resolved_by.map(UserId::as_uuid))
        .bind(request.requested_by.as_str())
        .bind(micros(request.created_at))
        .bind(micros(request.due_at))
        .bind(request.completed_at.map(micros))
        .bind(request.execute_after.map(micros))
        .bind(key)
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub async fn evaluation_exists(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    entry: AiAuditEntryId,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(EVALUATION_EXISTS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(entry.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

/// The caller locks the candidate before resolving, ordering this write against erasure. An
/// already resolved request never matches the update, even if two responses race.
pub async fn resolve(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
    resolver: UserId,
    resolution: Resolution,
    response: &str,
    now: Timestamp,
) -> Result<Option<PrivacyRequest>, DbError> {
    sqlx::query(&tenant_sql(RESOLVE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .bind(resolution.as_str())
        .bind(response)
        .bind(resolver.as_uuid())
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?
        .map(read)
        .transpose()
}

/// Erasure keeps counts and dispositions and clears both free-text fields.
pub(crate) async fn erase_text(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    const ERASE_TEXT: &str = "UPDATE privacy_requests SET message = NULL, response = NULL
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    sqlx::query(&tenant_sql(ERASE_TEXT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The candidate's erasure request, if there is one: at most one exists per candidate, so a
/// repeated erasure finds the first one's receipt. The caller holds the candidate's row.
pub(crate) async fn erasure_request(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Option<PrivacyRequest>, DbError> {
    const ERASURE: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM privacy_requests
          WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
            AND kind = 'erasure'"
    );
    sqlx::query(&tenant_sql(ERASURE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .map(read)
        .transpose()
}

/// Whether the candidate's erasure is `scheduled`: a legal hold delays it, and until it runs the
/// candidate can grant no consent and no AI processing happens (consent and privacy spec §7.6).
/// The caller holds the candidate's row, so a scheduling erasure cannot slip in between.
pub(crate) async fn erasure_scheduled(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<bool, DbError> {
    const SCHEDULED: &str = "SELECT EXISTS (
        SELECT 1 FROM privacy_requests
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
          AND kind = 'erasure' AND status = 'scheduled')";
    Ok(sqlx::query_scalar(&tenant_sql(SCHEDULED))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

/// Move a scheduled erasure later under the candidate lock. Never shorten an existing hold.
pub(crate) async fn defer_erasure(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
    until: Timestamp,
) -> Result<PrivacyRequest, DbError> {
    const DEFER: &str = concat!(
        "UPDATE privacy_requests
         SET execute_after = to_timestamp($4::float8 / 1000000)
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
           AND kind = 'erasure' AND status = 'scheduled'
           AND execute_after < to_timestamp($4::float8 / 1000000)
         RETURNING ",
        columns!()
    );
    let row = sqlx::query(&tenant_sql(DEFER))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .bind(micros(until))
        .fetch_one(tx.conn())
        .await?;
    read(row)
}

/// Marks a scheduled erasure completed at `now`. The caller holds the candidate's row.
pub(crate) async fn complete_erasure(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
    now: Timestamp,
) -> Result<Option<PrivacyRequest>, DbError> {
    const COMPLETE: &str = concat!(
        "UPDATE privacy_requests
         SET status = 'completed', completed_at = to_timestamp($4::float8 / 1000000)
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
           AND kind = 'erasure' AND status = 'scheduled'
         RETURNING ",
        columns!()
    );
    sqlx::query(&tenant_sql(COMPLETE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?
        .map(read)
        .transpose()
}
