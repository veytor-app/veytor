//! What a streamed export reads and writes beyond the request itself (ADR 0012 section 6): the
//! origin and the session an export request is bound to, the locks on the rows that carry the
//! caller's authority, and the ascending pages of the candidate's AI audit chain.

use jiff::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, PortalSessionId, UserId};
use crate::privacy::ai_audit::chain::ChainRow;
use crate::repo::ai_audit::criterion_names;
use crate::repo::{micros, tenant_sql};
use crate::tenancy::TenantTx;

/// The newest export request of one candidate that the portal route created for one session and
/// that is still open.
const OPEN_FOR_SESSION: &str = "\
SELECT id FROM privacy_requests
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND kind = 'export' AND status = 'open' AND origin = 'portal_export' AND export_session_id = $4
ORDER BY created_at DESC, id
LIMIT 1
FOR UPDATE";

/// The same, completed after `$5`.
const COMPLETED_FOR_SESSION: &str = "\
SELECT id FROM privacy_requests
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND kind = 'export' AND status = 'completed' AND origin = 'portal_export'
  AND export_session_id = $4 AND completed_at > to_timestamp($5::float8 / 1000000)
ORDER BY completed_at DESC, id
LIMIT 1
FOR UPDATE";

const BINDING: &str = "\
SELECT origin, export_session_id FROM privacy_requests
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

/// The first origin a request gets stays; the caller decides when the session changes.
const BIND: &str = "\
UPDATE privacy_requests SET origin = coalesce(origin, $4), export_session_id = $5
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const SHARE_PORTAL_SESSION: &str = "\
SELECT id FROM portal_sessions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3 AND id = $4
FOR SHARE";

const SHARE_MEMBERSHIPS: &str = "\
SELECT business_unit_id FROM business_unit_memberships
WHERE /*tenant*/organization_id = $1 AND user_id = $2
ORDER BY business_unit_id
FOR SHARE";

const HIGH_WATER: &str = "\
SELECT chain_seq FROM ai_scoring_audit_logs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
ORDER BY chain_seq DESC
LIMIT 1";

const PAGE: &str = concat!(
    "\
SELECT l.id, l.organization_id, l.business_unit_id, l.candidate_id, l.purpose, l.consent_id,
       l.feature, l.llm_purpose, l.provider, l.model, l.prompt_version, l.weights,
       l.input_digest, l.payload_digest, l.usage_record_id, l.request_id,
       (extract(epoch FROM l.occurred_at) * 1000000)::bigint AS occurred_at_micros,
       l.chain_version, l.chain_seq, l.prev_hash, l.row_hash, p.outcome,
       ",
    criterion_names!(),
    "
FROM ai_scoring_audit_logs l
LEFT JOIN ai_audit_payloads p ON p.entry_id = l.id AND p.organization_id = l.organization_id
     AND p.business_unit_id = l.business_unit_id AND p.candidate_id = l.candidate_id
WHERE /*tenant*/l.organization_id = $1 AND l.business_unit_id = $2 AND l.candidate_id = $3
  AND l.chain_seq > $4 AND l.chain_seq <= $5
ORDER BY l.chain_seq
LIMIT $6"
);

/// The queries of this module, for the REL-01 test.
pub const QUERIES: [&str; 8] = [
    OPEN_FOR_SESSION,
    COMPLETED_FOR_SESSION,
    BINDING,
    BIND,
    SHARE_PORTAL_SESSION,
    SHARE_MEMBERSHIPS,
    HIGH_WATER,
    PAGE,
];

/// The open portal self-service export of `session`, locked.
pub async fn open_for_session(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    session: Uuid,
) -> Result<Option<Uuid>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(OPEN_FOR_SESSION))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(session)
        .fetch_optional(tx.conn())
        .await?)
}

/// The latest portal self-service export of `session` completed after `since`, locked.
pub async fn completed_for_session(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    session: Uuid,
    since: Timestamp,
) -> Result<Option<Uuid>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(COMPLETED_FOR_SESSION))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(session)
        .bind(micros(since))
        .fetch_optional(tx.conn())
        .await?)
}

/// The origin and the session request `id` is bound to.
pub async fn binding(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
) -> Result<(Option<String>, Option<Uuid>), DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(BINDING))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .fetch_one(tx.conn())
        .await?;
    Ok((row.try_get("origin")?, row.try_get("export_session_id")?))
}

pub async fn bind(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
    origin: &str,
    session: Uuid,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(BIND))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id)
        .bind(origin)
        .bind(session)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Locks a portal session `FOR SHARE`, so a sign-out waits. `false` when it is gone.
pub async fn share_portal_session(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    session: PortalSessionId,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query(&tenant_sql(SHARE_PORTAL_SESSION))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(session.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .is_some())
}

/// Locks the user's memberships `FOR SHARE` until the transaction ends.
pub async fn share_memberships(tx: &mut TenantTx, user: UserId) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(SHARE_MEMBERSHIPS))
        .bind(organization_id.as_uuid())
        .bind(user.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    Ok(())
}

/// The `chain_seq` of the candidate's last entry, or `0` without one.
pub async fn high_water(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<i64, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(HIGH_WATER))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .unwrap_or(0))
}

/// One entry of an export page.
pub struct PageRow {
    pub entry: ChainRow,
    /// The evaluation, while it exists.
    pub outcome: Option<String>,
    /// What `criterion_names!` selects.
    pub criterion_names: Option<String>,
}

/// Up to `limit` entries of the candidate after `after_seq` and up to `up_to_seq`, oldest first,
/// each with its outcome while it exists.
pub async fn page(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    after_seq: i64,
    up_to_seq: i64,
    limit: i64,
) -> Result<Vec<PageRow>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(PAGE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(after_seq)
        .bind(up_to_seq)
        .bind(limit)
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok(PageRow {
                entry: crate::repo::ai_audit::read_row(row)?,
                outcome: row.try_get("outcome")?,
                criterion_names: row.try_get("criterion_names")?,
            })
        })
        .collect()
}
