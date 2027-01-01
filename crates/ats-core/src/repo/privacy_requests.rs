//! The privacy request register. Each query uses the transaction's organization. A request
//! addressed through the portal also has to match the principal's unit and candidate.

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::db::DbError;
use crate::fast_apply::ExportCompleteness;
use crate::ids::{AiAuditEntryId, BusinessUnitId, CandidateId, PortalSessionId, UserId};
use crate::privacy::audit::ReceivedVia;
use crate::privacy::requests::{
    IdentityConfirmedVia, Intake, PrivacyRequest, RequestKind, RequestStatus, RequestedBy,
    Resolution,
};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

macro_rules! columns {
    () => {
        "id, business_unit_id, candidate_id, kind, status, ai_audit_entry_id, message, resolution,
         response, resolved_by, requested_by, received_via, identity_checked_by,
         identity_confirmed_via, identity_checked_phone_revision, completeness,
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
        AND (status <> 'open' OR origin IS DISTINCT FROM 'portal_export')
        AND ($7::boolean IS NULL OR $7 =
             (status IN ('awaiting_identity_check', 'open', 'scheduled') AND due_at < to_timestamp($6::float8 / 1000000)))
      ORDER BY (status IN ('awaiting_identity_check', 'open', 'scheduled') AND due_at < to_timestamp($6::float8 / 1000000)) DESC,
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
    execute_after, client_request_id, received_via, identity_checked_by, identity_confirmed_via,
    identity_checked_phone_revision
) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
    to_timestamp($13::float8 / 1000000), to_timestamp($14::float8 / 1000000),
    to_timestamp($15::float8 / 1000000), to_timestamp($16::float8 / 1000000), $17,
    $18, $19, $20, $21)";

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
        intake: Intake {
            received_via: row
                .try_get::<Option<&str>, _>("received_via")?
                .map(|value| closed(value, ReceivedVia::parse))
                .transpose()?,
            identity_checked_by: row
                .try_get::<Option<Uuid>, _>("identity_checked_by")?
                .map(UserId::from_uuid),
            identity_confirmed_via: row
                .try_get::<Option<&str>, _>("identity_confirmed_via")?
                .map(|value| closed(value, IdentityConfirmedVia::parse))
                .transpose()?,
            identity_checked_phone_revision: row.try_get("identity_checked_phone_revision")?,
        },
        completeness: row
            .try_get::<Option<&str>, _>("completeness")?
            .map(|value| closed(value, ExportCompleteness::parse))
            .transpose()?,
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
        .bind(request.intake.received_via.map(ReceivedVia::as_str))
        .bind(request.intake.identity_checked_by.map(UserId::as_uuid))
        .bind(
            request
                .intake
                .identity_confirmed_via
                .map(IdentityConfirmedVia::as_str),
        )
        .bind(request.intake.identity_checked_phone_revision)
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

/// Records on request `id` the key that the filing portal session `session` proved. A session
/// that is gone leaves none, and such a request is withheld from the candidate.
pub async fn bind_proof(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
    session: PortalSessionId,
) -> Result<(), DbError> {
    const BIND_PROOF: &str = "UPDATE privacy_requests r
SET proof_kind = s.proof_kind, proof_key_digest = s.proof_key_digest
FROM portal_sessions s
WHERE /*tenant*/r.organization_id = $1 AND r.business_unit_id = $2 AND r.id = $3
  AND s.organization_id = r.organization_id AND s.business_unit_id = r.business_unit_id
  AND s.candidate_id = r.candidate_id AND s.id = $4";
    sqlx::query(&tenant_sql(BIND_PROOF))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .bind(session.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Clear only completed exports. The proof on a review or dispute still governs its visibility.
pub(crate) async fn clear_expired_export_proofs(
    tx: &mut TenantTx,
    portal_cutoff: Timestamp,
    handover_cutoff: Timestamp,
    limit: i64,
) -> Result<u64, DbError> {
    const CLEAR: &str = "WITH expired AS (
    SELECT id FROM privacy_requests
    WHERE /*tenant*/organization_id = $1 AND kind = 'export' AND status = 'completed'
      AND ((proof_kind IN ('email', 'phone') AND completed_at <= to_timestamp($2::float8 / 1000000))
        OR (proof_kind = 'identity_check' AND completed_at <= to_timestamp($3::float8 / 1000000)))
    ORDER BY id LIMIT $4 FOR UPDATE SKIP LOCKED
)
UPDATE privacy_requests r
SET proof_kind = NULL, proof_key_digest = NULL, proof_phone_revision = NULL
FROM expired
WHERE /*tenant*/r.organization_id = $1 AND r.id = expired.id";
    Ok(sqlx::query(&tenant_sql(CLEAR))
        .bind(tx.organization_id().as_uuid())
        .bind(micros(portal_cutoff))
        .bind(micros(handover_cutoff))
        .bind(limit)
        .execute(tx.conn())
        .await?
        .rows_affected())
}

/// Erasure keeps counts and dispositions and clears free text and all filing proofs.
pub(crate) async fn erase_text(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    const ERASE_TEXT: &str = "UPDATE privacy_requests
SET message = NULL, response = NULL, proof_kind = NULL, proof_key_digest = NULL, proof_phone_revision = NULL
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
pub async fn erasure_request(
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

/// The candidates of `candidates` whose erasure is `scheduled`.
pub(crate) async fn erasures_scheduled(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidates: &[CandidateId],
) -> Result<Vec<CandidateId>, DbError> {
    const SCHEDULED_AMONG: &str = "SELECT candidate_id FROM privacy_requests
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = ANY($3)
          AND kind = 'erasure' AND status = 'scheduled'";
    let ids: Vec<Uuid> = candidates.iter().map(|id| id.as_uuid()).collect();
    let found: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(SCHEDULED_AMONG))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(&ids)
        .fetch_all(tx.conn())
        .await?;
    Ok(found.into_iter().map(CandidateId::from_uuid).collect())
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
           AND kind = 'erasure' AND status IN ('awaiting_identity_check', 'open', 'scheduled')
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

/// The request, locked for the change that follows. The caller holds the candidate's row, so this
/// only orders two releases of one request.
pub async fn find_for_update(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
) -> Result<Option<PrivacyRequest>, DbError> {
    const FIND_FOR_UPDATE: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM privacy_requests
          WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
          FOR UPDATE"
    );
    sqlx::query(&tenant_sql(FIND_FOR_UPDATE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await?
        .map(read)
        .transpose()
}

/// How an `awaiting_identity_check` request is released.
#[derive(Debug, Clone, Copy)]
pub struct Release {
    pub via: IdentityConfirmedVia,
    pub checked_by: Option<UserId>,
    pub phone_revision: Option<i32>,
}

/// Moves a request out of `awaiting_identity_check` into `open`, recording who checked the
/// person, how, and the phone revision a statement was bound to. `None` when it is not waiting.
pub async fn release(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
    release: Release,
) -> Result<Option<PrivacyRequest>, DbError> {
    const RELEASE: &str = concat!(
        "UPDATE privacy_requests
         SET status = 'open', identity_confirmed_via = $4, identity_checked_by = $5,
             identity_checked_phone_revision = $6
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
           AND status = 'awaiting_identity_check'
         RETURNING ",
        columns!()
    );
    sqlx::query(&tenant_sql(RELEASE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .bind(release.via.as_str())
        .bind(release.checked_by.map(UserId::as_uuid))
        .bind(release.phone_revision)
        .fetch_optional(tx.conn())
        .await?
        .map(read)
        .transpose()
}

/// Completes an `open` export request at `now`.
pub async fn complete_export(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
    now: Timestamp,
) -> Result<Option<PrivacyRequest>, DbError> {
    const COMPLETE: &str = concat!(
        "UPDATE privacy_requests
         SET status = 'completed', completed_at = to_timestamp($4::float8 / 1000000)
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
           AND kind = 'export' AND status = 'open'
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

/// Called only by the winning staff completion, under the candidate and request locks.
/// Copy the checked revision from this row, never from enrollment or another request.
pub(crate) async fn bind_handover(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
) -> Result<(), DbError> {
    const BIND: &str = "UPDATE privacy_requests
        SET proof_kind = 'identity_check', proof_phone_revision = identity_checked_phone_revision,
            proof_key_digest = NULL
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
    sqlx::query(&tenant_sql(BIND))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The request and database times for a proof on this candidate's current phone.
/// Hold the request through the caller's checks, including against the expiry sweep.
pub(crate) async fn handover_times(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    id: Uuid,
    revision: i32,
) -> Result<Option<(Timestamp, Timestamp)>, DbError> {
    const HANDOVER: &str = "SELECT (extract(epoch FROM completed_at) * 1000000)::bigint,
                                  (extract(epoch FROM clock_timestamp()) * 1000000)::bigint
        FROM privacy_requests
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
          AND id = $4 AND kind = 'export' AND status = 'completed'
          AND proof_kind = 'identity_check' AND proof_phone_revision = $5
        FOR SHARE";
    let times: Option<(i64, i64)> = sqlx::query_as(&tenant_sql(HANDOVER))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(id)
        .bind(revision)
        .fetch_optional(tx.conn())
        .await?;
    Ok(times.map(|(completed, now)| (from_micros(completed), from_micros(now))))
}

/// Turns an `open` erasure request into `scheduled` for the end of a legal hold.
pub async fn schedule_erasure(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
    execute_after: Timestamp,
) -> Result<Option<PrivacyRequest>, DbError> {
    const SCHEDULE: &str = concat!(
        "UPDATE privacy_requests
         SET status = 'scheduled', execute_after = to_timestamp($4::float8 / 1000000)
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
           AND kind = 'erasure' AND status = 'open'
         RETURNING ",
        columns!()
    );
    let scheduled = sqlx::query(&tenant_sql(SCHEDULE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .bind(micros(execute_after))
        .fetch_optional(tx.conn())
        .await?
        .map(read)
        .transpose()?;
    // A scheduled erasure counts as no consent, so the talent data goes now (ADR 0012 section 5).
    if let Some(candidate) = scheduled.as_ref().map(|request| request.candidate_id) {
        crate::talent::enqueue_purge(tx, unit, candidate).await?;
    }
    Ok(scheduled)
}

/// Records whether the completed export `id` left anything out.
pub(crate) async fn set_completeness(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
    completeness: ExportCompleteness,
) -> Result<(), DbError> {
    const SET: &str = "UPDATE privacy_requests SET completeness = $4
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND kind = 'export'";
    sqlx::query(&tenant_sql(SET))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .bind(completeness.as_str())
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) async fn set_response(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
    response: &str,
) -> Result<(), DbError> {
    const SET: &str = "UPDATE privacy_requests SET response = $4
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
    sqlx::query(&tenant_sql(SET))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .bind(response)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Called only by the winning portal completion under the candidate lock.
pub(crate) async fn bind_export_proof(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    request: Uuid,
    kind: &str,
    digest: &[u8],
    revision: Option<i32>,
) -> Result<(), DbError> {
    const BIND: &str = "UPDATE privacy_requests SET proof_kind = $5, proof_key_digest = $6, proof_phone_revision = $7
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3 AND id = $4
          AND requested_by = 'candidate' AND kind = 'export' AND status = 'completed'";
    let rows = sqlx::query(&tenant_sql(BIND))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(request)
        .bind(kind)
        .bind(digest)
        .bind(revision)
        .execute(tx.conn())
        .await?;
    if rows.rows_affected() != 1 {
        return Err(DbError::Query("missing completed portal export".into()));
    }
    Ok(())
}

pub(crate) async fn portal_audio_deadline(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    request: Uuid,
    current: &crate::privacy::registry::CurrentKeys,
    revision: i32,
    redeem: bool,
) -> Result<Option<Timestamp>, DbError> {
    const PROOF: &str = "SELECT (extract(epoch FROM completed_at) * 1000000)::bigint
        FROM privacy_requests WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
          AND candidate_id = $3 AND id = $4 AND requested_by = 'candidate'
          AND kind = 'export' AND status = 'completed'
          AND (NOT $8 OR (completed_at <= clock_timestamp() AND completed_at > clock_timestamp() - interval '1 hour'))
          AND ((proof_kind = 'email' AND proof_key_digest = $5)
            OR (proof_kind = 'phone' AND proof_key_digest = $6 AND proof_phone_revision = $7
                AND EXISTS (SELECT 1 FROM candidates c WHERE c.organization_id = $1
                  AND c.business_unit_id = $2 AND c.id = $3 AND c.phone_enrolled_at + interval '12 months' > clock_timestamp())))";
    let completed: Option<i64> = sqlx::query_scalar(&tenant_sql(PROOF))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(request)
        .bind(current.email.as_ref().map(|key| key.as_slice()))
        .bind(current.phone.as_ref().map(|key| key.as_slice()))
        .bind(revision)
        .bind(redeem)
        .fetch_optional(tx.conn())
        .await?;
    Ok(completed.map(|time| from_micros(time) + jiff::SignedDuration::from_hours(1)))
}

pub(crate) async fn audio_owner(
    tx: &mut TenantTx,
    request: Uuid,
) -> Result<Option<(BusinessUnitId, CandidateId)>, DbError> {
    const OWNER: &str = "SELECT business_unit_id, candidate_id FROM privacy_requests
        WHERE /*tenant*/organization_id = $1 AND id = $2 AND kind = 'export' AND requested_by = 'candidate'";
    let row: Option<(Uuid, Uuid)> = sqlx::query_as(&tenant_sql(OWNER))
        .bind(tx.organization_id().as_uuid())
        .bind(request)
        .fetch_optional(tx.conn())
        .await?;
    Ok(row.map(|(unit, candidate)| {
        (
            BusinessUnitId::from_uuid(unit),
            CandidateId::from_uuid(candidate),
        )
    }))
}
