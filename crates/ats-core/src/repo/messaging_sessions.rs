//! Storage of screening sessions and their messages (async screening spec §5.3, §5.4).

use jiff::Timestamp;
use serde_json::Value;
use sqlx::types::Json;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, ChannelAccountId};
use crate::messaging::ChannelKind;
use crate::repo::{micros, tenant_sql};
use crate::tenancy::TenantTx;

#[derive(sqlx::FromRow)]
pub(crate) struct ExportedSessionRow {
    pub id: Uuid,
    pub job_title: String,
    pub channel: String,
    pub status: String,
    pub started_at_micros: i64,
    pub ended_at_micros: Option<i64>,
    pub recipient_unverified: bool,
    pub ai_review: String,
    pub questions_snapshot: Json<Value>,
}

#[derive(sqlx::FromRow)]
pub(crate) struct ExportedMessageRow {
    pub session_id: Uuid,
    pub direction: String,
    pub role: String,
    pub turn: i32,
    pub content_kind: String,
    pub body: Option<String>,
    pub template: Option<Json<Value>>,
    pub at_micros: i64,
}

/// The candidate's sessions, oldest first.
pub(crate) async fn export_sessions(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Vec<ExportedSessionRow>, DbError> {
    const SESSIONS: &str = "SELECT s.id, j.title AS job_title, s.channel, s.status,
    (extract(epoch FROM s.started_at) * 1000000)::bigint AS started_at_micros,
    (extract(epoch FROM s.ended_at) * 1000000)::bigint AS ended_at_micros,
    s.recipient_unverified_at IS NOT NULL AS recipient_unverified, s.ai_review,
    s.questions_snapshot
FROM messaging_sessions s
JOIN jobs j ON (j.organization_id, j.business_unit_id, j.id) =
    (s.organization_id, s.business_unit_id, s.job_id)
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.candidate_id = $3
ORDER BY s.started_at, s.id";
    Ok(sqlx::query_as(&tenant_sql(SESSIONS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?)
}

/// The messages of the candidate's sessions that an export may show: none of a session whose
/// recipient is unverified, as they may be another person's (spec §6.2).
pub(crate) async fn export_messages(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Vec<ExportedMessageRow>, DbError> {
    const MESSAGES: &str = "SELECT m.session_id, m.direction, m.role, m.turn, m.content_kind,
    m.body, m.template,
    (extract(epoch FROM coalesce(m.received_at, m.created_at)) * 1000000)::bigint AS at_micros
FROM messaging_messages m
JOIN messaging_sessions s ON (s.organization_id, s.business_unit_id, s.id) =
    (m.organization_id, m.business_unit_id, m.session_id)
WHERE /*tenant*/m.organization_id = $1 AND m.business_unit_id = $2 AND m.candidate_id = $3
    AND s.recipient_unverified_at IS NULL
ORDER BY m.session_id, m.turn, m.created_at, m.id";
    Ok(sqlx::query_as(&tenant_sql(MESSAGES))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?)
}

/// Ends the candidate's open sessions and removes the recipient, the bodies, and the provider
/// hashes of all of them; a delivery not yet sent is skipped (spec §7.14). The rows stay for the
/// funnel counts. The caller holds the candidate lock.
pub(crate) async fn erase(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    const SESSIONS: &str = "UPDATE messaging_sessions SET
    status = CASE WHEN ended_at IS NULL THEN 'expired' ELSE status END,
    end_reason = CASE WHEN ended_at IS NULL THEN 'candidate_erased' ELSE end_reason END,
    ended_at = coalesce(ended_at, to_timestamp($4::float8 / 1000000)),
    recipient_address = NULL, address_hash = NULL, reply_due_at = NULL, resume_pending = false
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    const MESSAGES: &str = "UPDATE messaging_messages SET
    body = NULL, template = NULL, provider_message_hash = NULL, held = false,
    delivery_status = CASE WHEN delivery_status IN ('pending', 'sending') THEN 'skipped'
        ELSE delivery_status END,
    outcome_code = CASE WHEN delivery_status IN ('pending', 'sending') THEN 'candidate_erased'
        ELSE outcome_code END,
    updated_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    // Sessions before messages: the lock order of spec §4.
    for statement in [SESSIONS, MESSAGES] {
        sqlx::query(&tenant_sql(statement))
            .bind(tx.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(micros(now))
            .execute(tx.conn())
            .await?;
    }
    Ok(())
}

/// What routing reads about an application.
#[derive(sqlx::FromRow)]
pub(crate) struct RoutedApplication {
    pub country_code: String,
    pub email: Option<String>,
    pub phone: Option<String>,
}

/// The job country and candidate contacts of `application` in `unit`, or `None` (also for
/// another organization's).
pub(crate) async fn routed_application(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<Option<RoutedApplication>, DbError> {
    const APPLICATION: &str = "SELECT j.location_country_code AS country_code, c.email, c.phone
FROM applications a
JOIN jobs j ON (j.organization_id, j.business_unit_id, j.id) =
    (a.organization_id, a.business_unit_id, a.job_id)
JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
    (a.organization_id, a.business_unit_id, a.candidate_id)
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = $3";
    Ok(sqlx::query_as(&tenant_sql(APPLICATION))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .fetch_optional(tx.conn())
        .await?)
}

/// The suppression of an address: `None` when there is none, and the unit that created it
/// (`None` when no unit is known) otherwise.
pub(crate) async fn suppression(
    tx: &mut TenantTx,
    channel: ChannelKind,
    address_hash: &[u8; 32],
) -> Result<Option<Option<BusinessUnitId>>, DbError> {
    const SUPPRESSION: &str = "SELECT business_unit_id FROM messaging_suppressions
WHERE /*tenant*/organization_id = $1 AND channel = $2 AND address_hash = $3";
    let unit: Option<Option<Uuid>> = sqlx::query_scalar(&tenant_sql(SUPPRESSION))
        .bind(tx.organization_id().as_uuid())
        .bind(channel.as_str())
        .bind(&address_hash[..])
        .fetch_optional(tx.conn())
        .await?;
    Ok(unit.map(|unit| unit.map(BusinessUnitId::from_uuid)))
}

/// Whether an open session of another application, in any unit, holds the address on the
/// account.
pub(crate) async fn address_in_use(
    tx: &mut TenantTx,
    account: ChannelAccountId,
    address_hash: &[u8; 32],
    application: Uuid,
) -> Result<bool, DbError> {
    const IN_USE: &str = "SELECT EXISTS (SELECT 1 FROM messaging_sessions
WHERE /*tenant*/organization_id = $1 AND account_id = $2 AND address_hash = $3
    AND application_id <> $4
    AND status IN ('initiated', 'awaiting_consent', 'in_question_loop'))";
    Ok(sqlx::query_scalar(&tenant_sql(IN_USE))
        .bind(tx.organization_id().as_uuid())
        .bind(account.as_uuid())
        .bind(&address_hash[..])
        .bind(application)
        .fetch_one(tx.conn())
        .await?)
}
