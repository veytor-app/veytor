//! Storage of screening sessions and their messages (async screening spec §5.3, §5.4).

use std::time::Duration;

use jiff::Timestamp;
use serde_json::Value;
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, ChannelAccountId, OrganizationId};
use crate::messaging::ChannelKind;
use crate::repo::{micros, record_query, tenant_sql};
use crate::tenancy::{SystemTx, TenantTx};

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
    pub id: Uuid,
    pub media_seconds: Option<i64>,
    pub media_bytes: Option<i32>,
    pub media_sha256: Option<Vec<u8>>,
    pub transcript: Option<String>,
    pub session_id: Uuid,
    pub direction: String,
    pub role: String,
    pub turn: i32,
    pub content_kind: String,
    pub body: Option<String>,
    pub template: Option<Json<Value>>,
    pub at_micros: i64,
}

/// Resolve just this page's audit references under the candidate lock.
/// Only a screening entry with a payload naming a verified session of this candidate
/// may expose its details. Missing, malformed and foreign session IDs stay hidden.
pub(crate) async fn verified_screening_entries(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    entries: &[Uuid],
) -> Result<std::collections::HashSet<Uuid>, DbError> {
    if entries.is_empty() {
        return Ok(Default::default());
    }
    const VERIFIED: &str = "SELECT p.entry_id FROM ai_audit_payloads p
        JOIN messaging_sessions s ON s.organization_id = p.organization_id
        AND s.business_unit_id = p.business_unit_id AND s.candidate_id = p.candidate_id
        AND s.id::text = p.outcome::jsonb ->> 'session_id'
        WHERE /*tenant*/p.organization_id = $1 AND p.business_unit_id = $2 AND p.candidate_id = $3
        AND p.entry_id = ANY($4) AND s.recipient_unverified_at IS NULL";
    let ids: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(VERIFIED))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(entries)
        .fetch_all(tx.conn())
        .await?;
    Ok(ids.into_iter().collect())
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
    const MESSAGES: &str = "SELECT m.id, m.session_id, m.direction, m.role, m.turn, m.content_kind,
    CASE WHEN m.media_upload_state = 'confirmed' THEN m.media_seconds END AS media_seconds,
    CASE WHEN m.media_upload_state = 'confirmed' THEN m.media_bytes END AS media_bytes,
    CASE WHEN m.media_upload_state = 'confirmed' THEN m.media_sha256 END AS media_sha256,
    m.body, m.template, m.transcript,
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

pub(crate) struct Erased {
    pub ended: Vec<(Uuid, String)>,
    pub objects: Vec<crate::storage::ObjectKey>,
}

/// Ends the candidate's open sessions and removes the recipient, the bodies, and the provider
/// hashes of all of them; a delivery not yet sent is skipped (spec §7.14). The rows stay for the
/// funnel counts. The caller holds the candidate lock.
pub(crate) async fn erase(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<Erased, DbError> {
    const OPEN: &str = "SELECT id, status FROM messaging_sessions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
    AND ended_at IS NULL
ORDER BY id FOR UPDATE";
    const SESSIONS: &str = "UPDATE messaging_sessions SET
    status = CASE WHEN ended_at IS NULL THEN 'expired' ELSE status END,
    end_reason = CASE WHEN ended_at IS NULL THEN 'candidate_erased' ELSE end_reason END,
    ended_at = coalesce(ended_at, to_timestamp($4::float8 / 1000000)),
    recipient_address = NULL, address_hash = NULL, reply_due_at = NULL, resume_pending = false,
    scoring_trigger_id = NULL
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    const MESSAGES: &str = "UPDATE messaging_messages SET
    media_ref = NULL, transcript = NULL, transcript_status = NULL, transcription_deadline = NULL,
    media_object_key = CASE WHEN media_upload_state = 'pending' THEN media_object_key END,
    media_upload_state = CASE WHEN media_upload_state = 'pending' THEN media_upload_state END,
    media_upload_until = CASE WHEN media_upload_state = 'pending' THEN media_upload_until END,
    media_bytes = NULL, media_seconds = NULL, media_sha256 = NULL,
    body = NULL, template = NULL, provider_message_hash = NULL, held = false,
    held_button = false, reply_context_hash = NULL,
    delivery_status = CASE WHEN delivery_status IN ('pending', 'sending') THEN 'skipped'
        ELSE delivery_status END,
    outcome_code = CASE WHEN delivery_status IN ('pending', 'sending') THEN 'candidate_erased'
        ELSE outcome_code END,
    updated_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    let ended: Vec<(Uuid, String)> = sqlx::query_as(&tenant_sql(OPEN))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    // Sessions before messages: the lock order of spec §4.
    let objects = super::screening_audio::confirmed_keys(
        tx,
        unit,
        super::screening_audio::Disposal::Candidate(candidate),
        now,
    )
    .await?;
    const EXPORTS: &str = "DELETE FROM screening_audio_exports
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    sqlx::query(&tenant_sql(EXPORTS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .execute(tx.conn())
        .await?;
    for statement in [SESSIONS, MESSAGES] {
        sqlx::query(&tenant_sql(statement))
            .bind(tx.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(micros(now))
            .execute(tx.conn())
            .await?;
    }
    Ok(Erased { ended, objects })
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

/// The candidate and job of `application` in `unit`, read before any lock.
pub(crate) async fn application_subject(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<Option<(Uuid, Uuid)>, DbError> {
    const SUBJECT: &str = "SELECT candidate_id, job_id FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
    Ok(sqlx::query_as(&tenant_sql(SUBJECT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .fetch_optional(tx.conn())
        .await?)
}

/// Locks the application `FOR SHARE`. The caller holds the candidate lock.
pub(crate) async fn lock_application(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<bool, DbError> {
    const LOCK: &str = "SELECT id FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR SHARE";
    let found: Option<Uuid> = sqlx::query_scalar(&tenant_sql(LOCK))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .fetch_optional(tx.conn())
        .await?;
    Ok(found.is_some())
}

/// Whether the application has an open session.
pub(crate) async fn open_session(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<Option<Uuid>, DbError> {
    const OPEN: &str = "SELECT id FROM messaging_sessions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
    AND status IN ('initiated', 'awaiting_consent', 'in_question_loop')";
    Ok(sqlx::query_scalar(&tenant_sql(OPEN))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .fetch_optional(tx.conn())
        .await?)
}

/// The transaction-level lock of one (organization, channel, address), which every start,
/// outbound claim, and suppression writer takes after its row locks (ADR 0018 A4). The keyed
/// digest already covers the organization and the channel.
pub(crate) async fn lock_address(
    tx: &mut TenantTx,
    address_hash: &[u8; 32],
) -> Result<(), DbError> {
    let mut first = [0u8; 8];
    first.copy_from_slice(&address_hash[..8]);
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(i64::from_be_bytes(first))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// A draw of the order sequence of phone proofs (ADR 0010 section 5).
pub(crate) async fn draw_proof_issue_seq(tx: &mut TenantTx) -> Result<i64, DbError> {
    Ok(sqlx::query_scalar("SELECT nextval('identity_order_seq')")
        .fetch_one(tx.conn())
        .await?)
}

/// A session as its start writes it: `initiated`, turn 1.
pub(crate) struct NewSession<'a> {
    pub id: Uuid,
    pub job: Uuid,
    pub application: Uuid,
    pub candidate: CandidateId,
    pub channel: ChannelKind,
    pub account: Option<ChannelAccountId>,
    pub address: &'a str,
    pub address_hash: &'a [u8; 32],
    pub locale: &'a str,
    pub questions: Value,
    pub notices: Value,
    pub contact_permission: Option<Value>,
    pub started_by: Value,
    pub now: Timestamp,
}

pub(crate) async fn insert_session(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    new: NewSession<'_>,
) -> Result<(), DbError> {
    const INSERT: &str = "INSERT INTO messaging_sessions
    (id, organization_id, business_unit_id, job_id, application_id, candidate_id, channel,
     account_id, recipient_address, address_hash, locale, status, ai_review, turn,
     questions_snapshot, notice_snapshot, contact_permission, started_by, started_at)
SELECT $4, $1, $2, $5, $3, $6, $7, $8, $9, $10, $11, 'initiated', 'pending', 1, $12, $13, $14,
    $15, to_timestamp($16::float8 / 1000000)
WHERE EXISTS (SELECT 1 FROM applications
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3)";
    sqlx::query(&tenant_sql(INSERT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(new.application)
        .bind(new.id)
        .bind(new.job)
        .bind(new.candidate.as_uuid())
        .bind(new.channel.as_str())
        .bind(new.account.map(ChannelAccountId::as_uuid))
        .bind(new.address)
        .bind(&new.address_hash[..])
        .bind(new.locale)
        .bind(Json(new.questions))
        .bind(Json(new.notices))
        .bind(new.contact_permission.map(Json))
        .bind(Json(new.started_by))
        .bind(micros(new.now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The opening of a session, `pending` delivery.
pub(crate) struct NewOpening<'a> {
    pub id: Uuid,
    pub session: Uuid,
    pub candidate: CandidateId,
    pub channel: ChannelKind,
    pub body: Option<&'a str>,
    pub template: Option<Value>,
    pub proof_issue_seq: Option<i64>,
    pub now: Timestamp,
}

pub(crate) async fn insert_opening(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    new: NewOpening<'_>,
) -> Result<(), DbError> {
    const INSERT: &str = "INSERT INTO messaging_messages
    (id, organization_id, business_unit_id, session_id, candidate_id, channel, direction, role,
     turn, content_kind, body, template, proof_issue_seq, delivery_status, created_at, updated_at)
SELECT $4, $1, $2, $3, $5, $6, 'outbound', 'opening', 1, $7, $8, $9, $10, 'pending',
    to_timestamp($11::float8 / 1000000), to_timestamp($11::float8 / 1000000)
WHERE EXISTS (SELECT 1 FROM messaging_sessions
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3)";
    let kind = if new.template.is_some() {
        "template"
    } else {
        "text"
    };
    sqlx::query(&tenant_sql(INSERT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(new.session)
        .bind(new.id)
        .bind(new.candidate.as_uuid())
        .bind(new.channel.as_str())
        .bind(kind)
        .bind(new.body)
        .bind(new.template.map(Json))
        .bind(new.proof_issue_seq)
        .bind(micros(new.now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// An open session that holds the address on the account, read before any lock.
#[derive(sqlx::FromRow)]
pub(crate) struct SessionSubject {
    pub id: Uuid,
    pub business_unit_id: Uuid,
    pub job_id: Uuid,
    pub application_id: Uuid,
    pub candidate_id: Uuid,
}

pub(crate) async fn open_session_of_address(
    tx: &mut TenantTx,
    account: ChannelAccountId,
    address_hash: &[u8; 32],
) -> Result<Option<SessionSubject>, DbError> {
    const OPEN: &str = "SELECT id, business_unit_id, job_id, application_id, candidate_id
FROM messaging_sessions
WHERE /*tenant*/organization_id = $1 AND account_id = $2 AND address_hash = $3
    AND status IN ('initiated', 'awaiting_consent', 'in_question_loop')";
    Ok(sqlx::query_as(&tenant_sql(OPEN))
        .bind(tx.organization_id().as_uuid())
        .bind(account.as_uuid())
        .bind(&address_hash[..])
        .fetch_optional(tx.conn())
        .await?)
}

/// The session `session`, read before any lock.
pub(crate) async fn session_subject(
    tx: &mut TenantTx,
    session: Uuid,
) -> Result<Option<SessionSubject>, DbError> {
    const SUBJECT: &str = "SELECT id, business_unit_id, job_id, application_id, candidate_id
FROM messaging_sessions
WHERE /*tenant*/organization_id = $1 AND id = $2";
    Ok(sqlx::query_as(&tenant_sql(SUBJECT))
        .bind(tx.organization_id().as_uuid())
        .bind(session)
        .fetch_optional(tx.conn())
        .await?)
}

/// The state of a session as its row lock reads it.
#[derive(sqlx::FromRow)]
pub(crate) struct LockedSession {
    pub ai_review: String,
    pub recipient_unverified: bool,
    pub channel: String,
    pub status: String,
    pub locale: String,
    pub turn: i32,
    pub resume_pending: bool,
    pub follow_up_pending: bool,
    pub reply_due_at_micros: Option<i64>,
    pub questions_snapshot: Json<Value>,
    pub notice_snapshot: Json<Value>,
}

pub(crate) async fn lock_session(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
) -> Result<Option<LockedSession>, DbError> {
    const LOCK: &str = "SELECT channel, status, locale, turn, resume_pending, follow_up_pending,
    ai_review, recipient_unverified_at IS NOT NULL AS recipient_unverified,
    (extract(epoch FROM reply_due_at) * 1000000)::bigint AS reply_due_at_micros,
    questions_snapshot, notice_snapshot
FROM messaging_sessions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR UPDATE";
    Ok(sqlx::query_as(&tenant_sql(LOCK))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .fetch_optional(tx.conn())
        .await?)
}

/// An outbound message of a session, as the attribution of a reply needs it.
#[derive(sqlx::FromRow)]
pub(crate) struct OutboundRow {
    pub role: String,
    pub turn: i32,
    pub question_id: Option<Uuid>,
    pub delivery_status: String,
    pub first_claimed_at_micros: Option<i64>,
    pub provider_message_hash: Option<Vec<u8>>,
    pub proof_issue_seq: Option<i64>,
}

/// The prompts of a session, oldest turn first.
pub(crate) async fn prompts(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
) -> Result<Vec<OutboundRow>, DbError> {
    const PROMPTS: &str = "SELECT role, turn, question_id, delivery_status,
    (extract(epoch FROM first_claimed_at) * 1000000)::bigint AS first_claimed_at_micros,
    provider_message_hash, proof_issue_seq
FROM messaging_messages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND session_id = $3
    AND direction = 'outbound' AND role IN ('opening', 'question', 'follow_up')
ORDER BY turn, created_at, id";
    Ok(sqlx::query_as(&tenant_sql(PROMPTS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .fetch_all(tx.conn())
        .await?)
}

/// The inbound messages that already count in `turn`.
pub(crate) async fn counted(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    turn: i32,
) -> Result<i64, DbError> {
    const COUNTED: &str = "SELECT count(*) FROM messaging_messages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND session_id = $3
    AND turn = $4 AND counted";
    Ok(sqlx::query_scalar(&tenant_sql(COUNTED))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(turn)
        .fetch_one(tx.conn())
        .await?)
}

/// Bind the provider reference to its own message and tenant.
pub(crate) fn media_context(
    organization_id: OrganizationId,
    message: Uuid,
) -> crate::secrets::SecretContext {
    crate::secrets::SecretContext {
        organization_id,
        table: "messaging_messages",
        column: "media_ref",
        row_id: Some(message),
    }
}

/// An inbound message as stored.
pub(crate) struct NewInbound<'a> {
    pub media_ref: Option<&'a [u8]>,
    pub id: Uuid,
    pub session: Uuid,
    pub candidate: CandidateId,
    pub channel: ChannelKind,
    pub role: &'static str,
    pub turn: i32,
    pub question_id: Option<Uuid>,
    pub content_kind: &'static str,
    pub body: Option<&'a str>,
    pub provider_message_hash: &'a [u8; 32],
    pub received_at: Timestamp,
    pub counted: bool,
    pub held: bool,
    pub now: Timestamp,
    /// The binding of a held message.
    pub held_button: bool,
    pub reply_context_hash: Option<&'a [u8; 32]>,
}

/// Stores the message; `false` when the provider's ID was stored before (spec §7.6).
pub(crate) async fn insert_inbound(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    new: NewInbound<'_>,
) -> Result<bool, DbError> {
    const INSERT: &str = "INSERT INTO messaging_messages
    (id, organization_id, business_unit_id, session_id, candidate_id, channel, direction, role,
     turn, question_id, content_kind, body, provider_message_hash, received_at, counted, held,
     created_at, updated_at, held_button, reply_context_hash, media_ref, transcript_status)
SELECT $4, $1, $2, $3, $5, $6, 'inbound', $7, $8, $9, $10, $11, $12,
    to_timestamp($13::float8 / 1000000), $14, $15,
    to_timestamp($16::float8 / 1000000), to_timestamp($16::float8 / 1000000), $17, $18, $19, CASE WHEN $19::bytea IS NOT NULL THEN 'pending' END
WHERE EXISTS (SELECT 1 FROM messaging_sessions
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3)
ON CONFLICT DO NOTHING";
    let result = sqlx::query(&tenant_sql(INSERT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(new.session)
        .bind(new.id)
        .bind(new.candidate.as_uuid())
        .bind(new.channel.as_str())
        .bind(new.role)
        .bind(new.turn)
        .bind(new.question_id)
        .bind(new.content_kind)
        .bind(new.body)
        .bind(&new.provider_message_hash[..])
        .bind(micros(new.received_at))
        .bind(new.counted)
        .bind(new.held)
        .bind(micros(new.now))
        .bind(new.held_button)
        .bind(new.reply_context_hash.map(|hash| hash.to_vec()))
        .bind(new.media_ref)
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// An outbound message of a running session, `pending` delivery.
pub(crate) struct NewOutbound<'a> {
    pub id: Uuid,
    pub session: Uuid,
    pub candidate: CandidateId,
    pub channel: ChannelKind,
    pub role: &'static str,
    pub turn: i32,
    pub question_id: Option<Uuid>,
    pub body: Option<&'a str>,
    pub template: Option<Value>,
    pub now: Timestamp,
}

pub(crate) async fn insert_outbound(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    new: NewOutbound<'_>,
) -> Result<(), DbError> {
    const INSERT: &str = "INSERT INTO messaging_messages
    (id, organization_id, business_unit_id, session_id, candidate_id, channel, direction, role,
     turn, question_id, content_kind, body, template, delivery_status, created_at, updated_at)
SELECT $4, $1, $2, $3, $5, $6, 'outbound', $7, $8, $9,
    CASE WHEN $12::jsonb IS NULL THEN 'text' ELSE 'template' END, $10, $12, 'pending',
    to_timestamp($11::float8 / 1000000), to_timestamp($11::float8 / 1000000)
WHERE EXISTS (SELECT 1 FROM messaging_sessions
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3)";
    sqlx::query(&tenant_sql(INSERT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(new.session)
        .bind(new.id)
        .bind(new.candidate.as_uuid())
        .bind(new.channel.as_str())
        .bind(new.role)
        .bind(new.turn)
        .bind(new.question_id)
        .bind(new.body)
        .bind(micros(new.now))
        .bind(new.template.map(Json))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Sends the session's first opening again as the prompt of `turn`: the same content and the
/// same phone-proof order (spec §5.4).
pub(crate) async fn repeat_opening(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    id: Uuid,
    turn: i32,
    now: Timestamp,
) -> Result<(), DbError> {
    const REPEAT: &str = "INSERT INTO messaging_messages
    (id, organization_id, business_unit_id, session_id, candidate_id, channel, direction, role,
     turn, content_kind, body, template, proof_issue_seq, delivery_status, created_at, updated_at)
SELECT $4, organization_id, business_unit_id, session_id, candidate_id, channel, 'outbound',
    'opening', $5, content_kind, body, template, proof_issue_seq, 'pending',
    to_timestamp($6::float8 / 1000000), to_timestamp($6::float8 / 1000000)
FROM messaging_messages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND session_id = $3
    AND role = 'opening'
ORDER BY turn, created_at, id
LIMIT 1";
    sqlx::query(&tenant_sql(REPEAT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(id)
        .bind(turn)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The fields of a session that an inbound message moves.
pub(crate) struct Progress {
    pub status: &'static str,
    pub turn: i32,
    pub ai_review: Option<&'static str>,
    pub ai_review_refusal: Option<&'static str>,
    pub current_question_index: Option<i16>,
    pub resume_pending: bool,
    /// Only an inbound message moves it.
    pub last_inbound_at: Option<Timestamp>,
    /// Set when the status is terminal.
    pub ended_at: Option<Timestamp>,
}

pub(crate) async fn advance(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    progress: Progress,
) -> Result<(), DbError> {
    if progress.status == "opted_out" {
        super::screening_audio::stop(
            tx,
            unit,
            session,
            progress
                .ended_at
                .ok_or_else(|| DbError::Query("missing stop time".into()))?,
        )
        .await?;
    }
    const ADVANCE: &str = "UPDATE messaging_sessions SET
    status = $4, turn = $5, ai_review = coalesce($6, ai_review),
    ai_review_refusal = coalesce($7, ai_review_refusal),
    current_question_index = CASE WHEN $4 = 'completed' THEN NULL
        ELSE coalesce($8, current_question_index) END,
    resume_pending = $9,
    last_inbound_at = greatest(last_inbound_at, to_timestamp($10::float8 / 1000000)),
    ended_at = to_timestamp($11::float8 / 1000000),
    reply_due_at = CASE WHEN $11::float8 IS NULL THEN reply_due_at END
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
    sqlx::query(&tenant_sql(ADVANCE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(progress.status)
        .bind(progress.turn)
        .bind(progress.ai_review)
        .bind(progress.ai_review_refusal)
        .bind(progress.current_question_index)
        .bind(progress.resume_pending)
        .bind(progress.last_inbound_at.map(micros))
        .bind(progress.ended_at.map(micros))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Moves a running reply deadline to at least `grace` after `now`; a session without one, or
/// ended, keeps none.
pub(crate) async fn extend_reply_deadline(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    now: Timestamp,
    grace: Duration,
) -> Result<(), DbError> {
    const EXTEND: &str = "UPDATE messaging_sessions SET reply_due_at =
    greatest(reply_due_at, to_timestamp($4::float8 / 1000000) + $5 * interval '1 second')
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND reply_due_at IS NOT NULL";
    sqlx::query(&tenant_sql(EXTEND))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(micros(now))
        .bind(grace.as_secs_f64())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Whether the acknowledgement of the session's choice has no final delivery result yet.
pub(crate) async fn acknowledgement_outstanding(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
) -> Result<bool, DbError> {
    const OUTSTANDING: &str = "SELECT EXISTS (SELECT 1 FROM messaging_messages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND session_id = $3
    AND direction = 'outbound' AND role = 'consent_ack'
    AND delivery_status IN ('pending', 'sending'))";
    Ok(sqlx::query_scalar(&tenant_sql(OUTSTANDING))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .fetch_one(tx.conn())
        .await?)
}

/// The question of the session that no delivery has claimed.
pub(crate) async fn pending_question(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
) -> Result<Option<Uuid>, DbError> {
    const PENDING: &str = "SELECT id FROM messaging_messages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND session_id = $3
    AND direction = 'outbound' AND role = 'question' AND delivery_status = 'pending'
ORDER BY turn, created_at, id LIMIT 1";
    Ok(sqlx::query_scalar(&tenant_sql(PENDING))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .fetch_optional(tx.conn())
        .await?)
}

/// Skips the prompts of the session that no delivery has claimed.
pub(crate) async fn skip_pending_prompts(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    now: Timestamp,
) -> Result<(), DbError> {
    const SKIP: &str = "UPDATE messaging_messages SET delivery_status = 'skipped',
    outcome_code = 'window_closed', updated_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND session_id = $3
    AND delivery_status = 'pending' AND role IN ('opening', 'question', 'follow_up', 'resume')";
    sqlx::query(&tenant_sql(SKIP))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Skips every message of the session that no delivery has claimed.
pub(crate) async fn skip_pending(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    now: Timestamp,
) -> Result<(), DbError> {
    const SKIP: &str = "UPDATE messaging_messages SET delivery_status = 'skipped',
    outcome_code = 'session_ended', updated_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND session_id = $3
    AND delivery_status = 'pending'";
    sqlx::query(&tenant_sql(SKIP))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The session of an outbound message, read before any lock.
pub(crate) async fn message_subject(
    tx: &mut TenantTx,
    message: Uuid,
) -> Result<Option<SessionSubject>, DbError> {
    const SUBJECT: &str = "SELECT s.id, s.business_unit_id, s.job_id, s.application_id,
    s.candidate_id
FROM messaging_messages m
JOIN messaging_sessions s ON (s.organization_id, s.id) = (m.organization_id, m.session_id)
WHERE /*tenant*/m.organization_id = $1 AND m.id = $2 AND m.direction = 'outbound'";
    Ok(sqlx::query_as(&tenant_sql(SUBJECT))
        .bind(tx.organization_id().as_uuid())
        .bind(message)
        .fetch_optional(tx.conn())
        .await?)
}

/// The session and the outbound message that a delivery receipt names, by the keyed hash of the
/// provider's message ID.
#[derive(sqlx::FromRow)]
pub(crate) struct ReceiptTarget {
    pub message: Uuid,
    pub role: String,
    #[sqlx(flatten)]
    pub subject: SessionSubject,
}

pub(crate) async fn receipt_target(
    tx: &mut TenantTx,
    channel: ChannelKind,
    hash: &[u8; 32],
) -> Result<Option<ReceiptTarget>, DbError> {
    const TARGET: &str = "SELECT m.id AS message, m.role, s.id, s.business_unit_id, s.job_id,
    s.application_id, s.candidate_id
FROM messaging_messages m
JOIN messaging_sessions s ON (s.organization_id, s.id) = (m.organization_id, m.session_id)
WHERE /*tenant*/m.organization_id = $1 AND m.channel = $2 AND m.direction = 'outbound'
    AND m.provider_message_hash = $3";
    Ok(sqlx::query_as(&tenant_sql(TARGET))
        .bind(tx.organization_id().as_uuid())
        .bind(channel.as_str())
        .bind(&hash[..])
        .fetch_optional(tx.conn())
        .await?)
}

/// Whether the account has an outbound message whose send has no recorded result.
pub(crate) async fn has_send_in_flight(
    tx: &mut TenantTx,
    account: ChannelAccountId,
) -> Result<bool, DbError> {
    const IN_FLIGHT: &str = "SELECT 1
FROM messaging_messages m
JOIN messaging_sessions s ON (s.organization_id, s.id) = (m.organization_id, m.session_id)
WHERE /*tenant*/m.organization_id = $1 AND s.account_id = $2 AND m.direction = 'outbound'
    AND m.delivery_status = 'sending'
LIMIT 1";
    let found: Option<i32> = sqlx::query_scalar(&tenant_sql(IN_FLIGHT))
        .bind(tx.organization_id().as_uuid())
        .bind(account.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    Ok(found.is_some())
}

/// Moves an accepted message forward to `status` when it is in one of the states `from`; returns
/// whether it did.
pub(crate) async fn advance_delivery(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    status: &'static str,
    from: &[&str],
) -> Result<bool, DbError> {
    const ADVANCE: &str = "UPDATE messaging_messages SET delivery_status = $4, updated_at = now()
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND delivery_status = ANY($5)";
    let done = sqlx::query(&tenant_sql(ADVANCE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .bind(status)
        .bind(from)
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

/// The database clock, read now rather than at the start of the transaction.
pub(crate) async fn database_now(tx: &mut TenantTx) -> Result<Timestamp, DbError> {
    let micros: i64 =
        sqlx::query_scalar("SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint")
            .fetch_one(tx.conn())
            .await?;
    Timestamp::from_microsecond(micros).map_err(|err| DbError::Query(Box::new(err)))
}

/// What a send needs of its session. It holds candidate data: no `Debug`.
#[derive(sqlx::FromRow)]
pub(crate) struct SendFacts {
    pub account_id: Option<Uuid>,
    pub recipient_address: Option<String>,
    pub address_hash: Option<Vec<u8>>,
    pub last_inbound_at_micros: Option<i64>,
}

pub(crate) async fn send_facts(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
) -> Result<Option<SendFacts>, DbError> {
    const FACTS: &str = "SELECT account_id, recipient_address, address_hash,
    (extract(epoch FROM last_inbound_at) * 1000000)::bigint AS last_inbound_at_micros
FROM messaging_sessions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
    Ok(sqlx::query_as(&tenant_sql(FACTS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .fetch_optional(tx.conn())
        .await?)
}

/// Locks the account `FOR SHARE`; `false` when it is not active or its verification material,
/// routing identity or status changed since `revision` (ADR 0018 A2).
pub(crate) async fn lock_verified_account(
    tx: &mut TenantTx,
    account: ChannelAccountId,
    revision: i64,
) -> Result<bool, DbError> {
    const LOCK: &str = "SELECT status = 'active' AND verification_revision = $3
FROM messaging_channel_accounts
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR SHARE";
    let verified: Option<bool> = sqlx::query_scalar(&tenant_sql(LOCK))
        .bind(tx.organization_id().as_uuid())
        .bind(account.as_uuid())
        .bind(revision)
        .fetch_optional(tx.conn())
        .await?;
    Ok(verified.unwrap_or(false))
}

/// Locks the account `FOR SHARE`; `false` when it is not active.
pub(crate) async fn lock_active_account(
    tx: &mut TenantTx,
    account: ChannelAccountId,
) -> Result<bool, DbError> {
    const LOCK: &str = "SELECT status = 'active' FROM messaging_channel_accounts
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR SHARE";
    let active: Option<bool> = sqlx::query_scalar(&tenant_sql(LOCK))
        .bind(tx.organization_id().as_uuid())
        .bind(account.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    Ok(active.unwrap_or(false))
}

/// An outbound message as its delivery locks it. It holds candidate data: no `Debug`.
#[derive(sqlx::FromRow)]
pub(crate) struct DeliveryRow {
    pub role: String,
    pub body: Option<String>,
    pub template: Option<Json<Value>>,
    pub delivery_status: String,
    pub outcome_code: Option<String>,
    pub claim_token: Option<Uuid>,
    pub claim_is_live: bool,
    pub attempts: i16,
}

macro_rules! delivery_row {
    ($wait:literal) => {
        concat!(
            "SELECT role, body, template, delivery_status,
    outcome_code, claim_token, coalesce(claimed_until > clock_timestamp(), false) AS claim_is_live,
    attempts
FROM messaging_messages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND direction = 'outbound'
FOR UPDATE",
            $wait
        )
    };
}

const DELIVERY_ROW: &str = delivery_row!("");
const DELIVERY_ROW_UNLESS_HELD: &str = delivery_row!(" SKIP LOCKED");

/// Locks the message, waiting for another holder.
pub(crate) async fn lock_delivery(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
) -> Result<Option<DeliveryRow>, DbError> {
    Ok(sqlx::query_as(&tenant_sql(DELIVERY_ROW))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .fetch_optional(tx.conn())
        .await?)
}

/// Locks the message, or `None` when another delivery holds it.
pub(crate) async fn lock_delivery_unless_held(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
) -> Result<Option<DeliveryRow>, DbError> {
    Ok(sqlx::query_as(&tenant_sql(DELIVERY_ROW_UNLESS_HELD))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .fetch_optional(tx.conn())
        .await?)
}

/// Claims the message for `claim` and counts the attempt; returns the claim's token. The first
/// claim's time is kept by every later one.
pub(crate) async fn claim(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    claim: Duration,
) -> Result<Uuid, DbError> {
    const CLAIM: &str = "UPDATE messaging_messages SET delivery_status = 'sending',
    attempts = attempts + 1, claim_token = gen_random_uuid(),
    claimed_until = clock_timestamp() + $4 * interval '1 second',
    first_claimed_at = coalesce(first_claimed_at, clock_timestamp()),
    updated_at = clock_timestamp()
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
RETURNING claim_token";
    Ok(sqlx::query_scalar(&tenant_sql(CLAIM))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .bind(claim.as_secs_f64())
        .fetch_one(tx.conn())
        .await?)
}

/// Writes the delivery status of a message and, when it did not go, why.
pub(crate) async fn set_delivery(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    status: &'static str,
    outcome: Option<&'static str>,
    provider_hash: Option<&[u8; 32]>,
) -> Result<(), DbError> {
    const SET: &str = "UPDATE messaging_messages SET delivery_status = $4, outcome_code = $5,
    provider_message_hash = coalesce($6, provider_message_hash), claimed_until = NULL,
    claim_token = NULL, updated_at = clock_timestamp()
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
    sqlx::query(&tenant_sql(SET))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .bind(status)
        .bind(outcome)
        .bind(provider_hash.map(|hash| &hash[..]))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Records that a message of the session was sent: a prompt starts the reply deadline, and the
/// opening moves an `initiated` session to `awaiting_consent`.
pub(crate) async fn mark_sent(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    now: Timestamp,
    reply_days: Option<u32>,
    opening: bool,
) -> Result<(), DbError> {
    const MARK: &str = "UPDATE messaging_sessions SET
    last_outbound_at = to_timestamp($4::float8 / 1000000),
    reply_due_at = coalesce(
        to_timestamp($4::float8 / 1000000) + $5::int * interval '1 day', reply_due_at),
    status = CASE WHEN $6 AND status = 'initiated' THEN 'awaiting_consent' ELSE status END,
    opening_sent_at = CASE WHEN $6
        THEN coalesce(opening_sent_at, to_timestamp($4::float8 / 1000000))
        ELSE opening_sent_at END
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND status IN ('initiated', 'awaiting_consent', 'in_question_loop')";
    sqlx::query(&tenant_sql(MARK))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(micros(now))
        .bind(reply_days.and_then(|days| i32::try_from(days).ok()))
        .bind(opening)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Ends an open session, so nothing more is expected of the candidate.
pub(crate) async fn end(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    status: &'static str,
    reason: Option<&'static str>,
    now: Timestamp,
) -> Result<(), DbError> {
    if status == "opted_out" {
        super::screening_audio::stop(tx, unit, session, now).await?;
    }
    const END: &str = "UPDATE messaging_sessions SET status = $4, end_reason = $5,
    ended_at = to_timestamp($6::float8 / 1000000), reply_due_at = NULL, resume_pending = false
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND status IN ('initiated', 'awaiting_consent', 'in_question_loop')";
    sqlx::query(&tenant_sql(END))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(status)
        .bind(reason)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) async fn set_resume_pending(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
) -> Result<(), DbError> {
    const SET: &str = "UPDATE messaging_sessions SET resume_pending = true
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
    sqlx::query(&tenant_sql(SET))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// An inbound message that waits for its prompt's send result. It holds candidate data: no
/// `Debug`.
#[derive(sqlx::FromRow)]
pub(crate) struct HeldRow {
    pub has_media: bool,
    pub id: Uuid,
    pub body: Option<String>,
    pub received_at_micros: i64,
    pub held_button: bool,
    pub reply_context_hash: Option<Vec<u8>>,
}

pub(crate) async fn held(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
) -> Result<Vec<HeldRow>, DbError> {
    const HELD: &str = "SELECT id, body, media_ref IS NOT NULL AS has_media,
    (extract(epoch FROM received_at) * 1000000)::bigint AS received_at_micros,
    held_button, reply_context_hash
FROM messaging_messages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND session_id = $3 AND held
ORDER BY received_at, created_at, id";
    Ok(sqlx::query_as(&tenant_sql(HELD))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .fetch_all(tx.conn())
        .await?)
}

/// What a held message turned out to be.
pub(crate) struct Released {
    pub role: &'static str,
    pub turn: i32,
    pub question_id: Option<Uuid>,
    pub counted: bool,
    /// Without it the text goes.
    pub keep_body: bool,
}

pub(crate) async fn release(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    released: Released,
) -> Result<(), DbError> {
    const RELEASE: &str = "UPDATE messaging_messages SET held = false, counted = $4, role = $5,
    turn = $6, question_id = $7, body = CASE WHEN $8 THEN body END,
    media_ref = CASE WHEN $4 THEN media_ref END,
    transcript_status = CASE WHEN $4 THEN transcript_status END,
    held_button = false, reply_context_hash = NULL, updated_at = clock_timestamp()
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
    sqlx::query(&tenant_sql(RELEASE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .bind(released.counted)
        .bind(released.role)
        .bind(released.turn)
        .bind(released.question_id)
        .bind(released.keep_body)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Adds the address to the opt-out list, once. The caller holds the address lock.
pub(crate) async fn suppress(
    tx: &mut TenantTx,
    channel: ChannelKind,
    address_hash: &[u8; 32],
    unit: Option<BusinessUnitId>,
    source: &'static str,
    now: Timestamp,
) -> Result<(), DbError> {
    const SUPPRESS: &str = "INSERT INTO messaging_suppressions
    (organization_id, channel, address_hash, business_unit_id, source, created_at)
VALUES ($1, $2, $3, $4, $6, to_timestamp($5::float8 / 1000000))
ON CONFLICT DO NOTHING";
    record_query(SUPPRESS);
    sqlx::query(SUPPRESS)
        .bind(tx.organization_id().as_uuid())
        .bind(channel.as_str())
        .bind(&address_hash[..])
        .bind(unit.map(BusinessUnitId::as_uuid))
        .bind(micros(now))
        .bind(source)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The inbound messages a turn job works on: the counted ones and a resume reply, oldest first,
/// with whether each is the resume reply.
pub(crate) async fn turn_inputs(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    turn: i32,
) -> Result<Vec<(Uuid, bool)>, DbError> {
    const INPUTS: &str = "SELECT id, role = 'resume_reply' FROM messaging_messages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND session_id = $3
    AND turn = $4 AND direction = 'inbound' AND (counted OR role = 'resume_reply')
ORDER BY created_at, id";
    Ok(sqlx::query_as(&tenant_sql(INPUTS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(turn)
        .fetch_all(tx.conn())
        .await?)
}

/// Gives the turn's execution to a new claim of `lease`; an earlier one loses it.
pub(crate) async fn claim_turn(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    lease: Duration,
    trigger: Uuid,
) -> Result<Option<(Uuid, bool)>, DbError> {
    const CLAIM: &str = "UPDATE messaging_sessions SET turn_claim_token = gen_random_uuid(),
    turn_claimed_until = clock_timestamp() + $4 * interval '1 second'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND (scoring_trigger_id IS DISTINCT FROM $5 OR turn_claimed_until IS NULL
         OR turn_claimed_until <= clock_timestamp())
RETURNING turn_claim_token, scoring_trigger_id IS NOT DISTINCT FROM $5";
    Ok(sqlx::query_as(&tenant_sql(CLAIM))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(lease.as_secs_f64())
        .bind(trigger)
        .fetch_optional(tx.conn())
        .await?)
}

/// Spend the trigger under the session lock before handing the request to the gateway.
/// A lease retry may finish the turn, but only a newer answer can authorize another call.
pub(crate) async fn reserve_scoring(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    token: Uuid,
    trigger: Uuid,
) -> Result<bool, DbError> {
    const RESERVE: &str = "UPDATE messaging_sessions SET scoring_trigger_id = $5
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
        AND turn_claim_token = $4 AND turn_claimed_until > clock_timestamp()
        AND scoring_trigger_id IS DISTINCT FROM $5";
    Ok(sqlx::query(&tenant_sql(RESERVE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(token)
        .bind(trigger)
        .execute(tx.conn())
        .await?
        .rows_affected()
        == 1)
}

/// Ends the claim of `token`; `false` when it is no longer this execution's or its lease ran out.
pub(crate) async fn release_turn(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    token: Uuid,
) -> Result<bool, DbError> {
    const RELEASE: &str = "UPDATE messaging_sessions SET turn_claim_token = NULL,
    turn_claimed_until = NULL
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND turn_claim_token = $4 AND turn_claimed_until > clock_timestamp()";
    let released = sqlx::query(&tenant_sql(RELEASE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(token)
        .execute(tx.conn())
        .await?;
    Ok(released.rows_affected() == 1)
}

/// Why the sweep looks at a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Due {
    /// Its reply deadline passed.
    NoReply,
    /// Its channel account is disabled.
    AccountDisabled,
    /// A turn job claimed its turn and never decided.
    LostTurn,
}

/// Up to `limit` open sessions that meet `due` at `now`.
pub(crate) async fn due_sessions(
    tx: &mut TenantTx,
    due: Due,
    now: Timestamp,
    limit: i64,
) -> Result<Vec<SessionSubject>, DbError> {
    macro_rules! sweep {
        ($condition:literal) => {
            concat!(
                "SELECT s.id, s.business_unit_id, s.job_id, s.application_id, s.candidate_id
FROM messaging_sessions s
WHERE /*tenant*/s.organization_id = $1
    AND s.status IN ('initiated', 'awaiting_consent', 'in_question_loop')
    AND ",
                $condition,
                " ORDER BY s.started_at, s.id LIMIT $3"
            )
        };
    }
    let query = match due {
        Due::NoReply => sweep!("s.reply_due_at <= to_timestamp($2::float8 / 1000000)"),
        Due::AccountDisabled => sweep!(
            "$2::float8 IS NOT NULL AND EXISTS (SELECT 1 FROM messaging_channel_accounts a
    WHERE a.organization_id = s.organization_id AND a.id = s.account_id AND a.status <> 'active')"
        ),
        Due::LostTurn => sweep!("s.turn_claimed_until <= to_timestamp($2::float8 / 1000000)"),
    };
    Ok(sqlx::query_as(&tenant_sql(query))
        .bind(tx.organization_id().as_uuid())
        .bind(micros(now))
        .bind(limit)
        .fetch_all(tx.conn())
        .await?)
}

/// Up to `limit` messages left deliverable and untouched since `before`.
pub(crate) async fn stale_deliveries(
    tx: &mut TenantTx,
    before: Timestamp,
    limit: i64,
) -> Result<Vec<Uuid>, DbError> {
    const STALE: &str = "SELECT id FROM messaging_messages
WHERE /*tenant*/organization_id = $1 AND direction = 'outbound'
    AND updated_at < to_timestamp($2::float8 / 1000000)
    AND (delivery_status = 'pending'
        OR (delivery_status = 'sending' AND claimed_until < clock_timestamp()))
ORDER BY updated_at, id LIMIT $3";
    Ok(sqlx::query_scalar(&tenant_sql(STALE))
        .bind(tx.organization_id().as_uuid())
        .bind(micros(before))
        .bind(limit)
        .fetch_all(tx.conn())
        .await?)
}

/// System scope: the organization of one session, and nothing else about it.
pub(crate) async fn organization_of(pool: &PgPool, session: Uuid) -> Result<Option<Uuid>, DbError> {
    const ORGANIZATION: &str = "SELECT organization_id FROM messaging_sessions WHERE id = $1";
    let mut tx = SystemTx::begin(pool).await?;
    record_query(ORGANIZATION);
    let organization = sqlx::query_scalar(ORGANIZATION)
        .bind(session)
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(organization)
}

/// What the candidate's page reads of a session.
#[derive(sqlx::FromRow)]
pub(crate) struct PageRow {
    pub business_unit_id: Uuid,
    pub job_id: Uuid,
    pub channel: String,
    pub status: String,
    pub end_reason: Option<String>,
    pub recipient_unverified: bool,
    pub anonymized: bool,
    pub locale: String,
    pub ai_review: String,
    pub ai_review_refusal: Option<String>,
}

pub(crate) async fn page(tx: &mut TenantTx, session: Uuid) -> Result<Option<PageRow>, DbError> {
    // One statement: the session and its candidate are of one snapshot.
    const PAGE: &str = "SELECT s.business_unit_id, s.job_id, s.channel, s.status, s.end_reason,
    s.recipient_unverified_at IS NOT NULL AS recipient_unverified,
    c.anonymized_at IS NOT NULL AS anonymized, s.locale, s.ai_review, s.ai_review_refusal
FROM messaging_sessions s
JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
    (s.organization_id, s.business_unit_id, s.candidate_id)
WHERE /*tenant*/s.organization_id = $1 AND s.id = $2";
    Ok(sqlx::query_as(&tenant_sql(PAGE))
        .bind(tx.organization_id().as_uuid())
        .bind(session)
        .fetch_optional(tx.conn())
        .await?)
}

/// System scope: the organizations with an open session or a deliverable message, in ID order.
pub(crate) async fn organizations_with_open_work(pool: &PgPool) -> Result<Vec<Uuid>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let organizations = sqlx::query_scalar(
        "SELECT organization_id FROM messaging_sessions
WHERE status IN ('initiated', 'awaiting_consent', 'in_question_loop')
UNION
SELECT organization_id FROM messaging_messages
WHERE (direction = 'outbound' AND delivery_status IN ('pending', 'sending'))
    OR media_upload_state = 'pending' OR transcription_deadline IS NOT NULL
ORDER BY organization_id",
    )
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(organizations)
}

/// A session of a candidate whose recipient differs from a corrected contact.
#[derive(sqlx::FromRow)]
pub(crate) struct CorrectedRow {
    pub id: Uuid,
    pub application_id: Uuid,
    pub status: String,
}

/// The sessions of `candidate` on `channels` whose snapshot is not `address`, in ID order.
pub(crate) async fn sessions_on_another_address(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    channels: &[&str],
    address: Option<&str>,
) -> Result<Vec<CorrectedRow>, DbError> {
    const OTHER: &str = "SELECT id, application_id, status FROM messaging_sessions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
    AND channel = ANY($4) AND recipient_address IS DISTINCT FROM $5
ORDER BY id";
    Ok(sqlx::query_as(&tenant_sql(OTHER))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(channels)
        .bind(address)
        .fetch_all(tx.conn())
        .await?)
}

/// Marks a session `recipient_unverified`; a mark that is already set keeps its time.
pub(crate) async fn mark_unverified(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    now: Timestamp,
) -> Result<(), DbError> {
    const MARK: &str = "UPDATE messaging_sessions
SET recipient_unverified_at = coalesce(recipient_unverified_at, to_timestamp($4::float8 / 1000000))
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
    sqlx::query(&tenant_sql(MARK))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Lifts the mark of a marked session and records who lifted it. False when it was not marked.
pub(crate) async fn confirm_recipient(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    confirmed: &Value,
) -> Result<bool, DbError> {
    const CONFIRM: &str = "UPDATE messaging_sessions
SET recipient_unverified_at = NULL, recipient_confirmed = $4
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
    AND recipient_unverified_at IS NOT NULL";
    let done = sqlx::query(&tenant_sql(CONFIRM))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(confirmed)
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether `message` belongs to a session of `candidate` on `channels` that ran on another
/// address than `address`.
pub(crate) async fn message_ran_elsewhere(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    message: Uuid,
    channels: &[&str],
    address: Option<&str>,
) -> Result<bool, DbError> {
    const ELSEWHERE: &str = "SELECT EXISTS (SELECT 1 FROM messaging_messages m
JOIN messaging_sessions s ON (s.organization_id, s.id) = (m.organization_id, m.session_id)
WHERE /*tenant*/m.organization_id = $1 AND m.business_unit_id = $2 AND m.candidate_id = $3
    AND m.id = $4 AND s.channel = ANY($5) AND s.recipient_address IS DISTINCT FROM $6)";
    Ok(sqlx::query_scalar(&tenant_sql(ELSEWHERE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(message)
        .bind(channels)
        .bind(address)
        .fetch_one(tx.conn())
        .await?)
}

/// A session as staff read it. It names a candidate's session: no `Debug`.
#[derive(sqlx::FromRow)]
pub(crate) struct ViewRow {
    pub overall_score: Option<i32>,
    pub id: Uuid,
    pub application_id: Uuid,
    pub candidate_id: Uuid,
    pub channel: String,
    pub status: String,
    pub end_reason: Option<String>,
    pub recipient_unverified: bool,
    pub recipient_confirmed: Option<Json<Value>>,
    pub ai_review: String,
    pub ai_review_refusal: Option<String>,
    pub locale: String,
    pub started_by: Json<Value>,
    pub started_at_micros: i64,
    pub ended_at_micros: Option<i64>,
    pub questions_snapshot: Json<Value>,
}

/// The session `session` of `unit`, or else every session of `application`, newest first.
pub(crate) async fn view(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Option<Uuid>,
    session: Option<Uuid>,
) -> Result<Vec<ViewRow>, DbError> {
    const VIEW: &str = "SELECT id, application_id, candidate_id, channel, status, end_reason,
    CASE WHEN recipient_unverified_at IS NULL THEN (
        SELECT round(avg(a.score))::integer FROM screening_answer_scores a
        JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
            (a.organization_id, a.business_unit_id, a.candidate_id)
        WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2
          AND a.session_id = messaging_sessions.id AND c.anonymized_at IS NULL
    ) END AS overall_score,
    recipient_unverified_at IS NOT NULL AS recipient_unverified, recipient_confirmed, ai_review,
    ai_review_refusal, locale, started_by,
    (extract(epoch FROM started_at) * 1000000)::bigint AS started_at_micros,
    (extract(epoch FROM ended_at) * 1000000)::bigint AS ended_at_micros, questions_snapshot
FROM messaging_sessions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
    AND ($3::uuid IS NULL OR application_id = $3) AND ($4::uuid IS NULL OR id = $4)
ORDER BY started_at DESC, id";
    Ok(sqlx::query_as(&tenant_sql(VIEW))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .bind(session)
        .fetch_all(tx.conn())
        .await?)
}

/// Whether `application` is one of `unit`.
pub(crate) async fn application_exists(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<bool, DbError> {
    const EXISTS: &str = "SELECT EXISTS (SELECT 1 FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3)";
    Ok(sqlx::query_scalar(&tenant_sql(EXISTS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .fetch_one(tx.conn())
        .await?)
}

/// A message of a session's timeline. It holds candidate data: no `Debug`.
#[derive(sqlx::FromRow)]
pub(crate) struct TimelineRow {
    pub media_seconds: Option<i64>,
    pub media_bytes: Option<i32>,
    pub transcript: Option<String>,
    pub transcript_status: Option<String>,
    pub id: Uuid,
    pub direction: String,
    pub role: String,
    pub turn: i32,
    pub question_id: Option<Uuid>,
    pub content_kind: String,
    pub body: Option<String>,
    pub template: Option<Json<Value>>,
    pub delivery_status: Option<String>,
    pub outcome_code: Option<String>,
    pub at_micros: i64,
}

pub(crate) async fn timeline(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
) -> Result<Vec<TimelineRow>, DbError> {
    const TIMELINE: &str = "SELECT id, direction, role, turn, question_id, content_kind, body,
    template, delivery_status, outcome_code, transcript, transcript_status,
    CASE WHEN media_upload_state = 'confirmed' THEN media_seconds END AS media_seconds,
    CASE WHEN media_upload_state = 'confirmed' THEN media_bytes END AS media_bytes,
    (extract(epoch FROM coalesce(received_at, created_at)) * 1000000)::bigint AS at_micros
FROM messaging_messages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND session_id = $3
ORDER BY turn, created_at, id";
    Ok(sqlx::query_as(&tenant_sql(TIMELINE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .fetch_all(tx.conn())
        .await?)
}

#[derive(sqlx::FromRow)]
pub(crate) struct ScorePart {
    pub id: Uuid,
    pub audio: bool,
    pub transcript_status: Option<String>,
    pub follow_up: bool,
    pub text: Option<String>,
}

pub(crate) async fn score_parts(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    question: Uuid,
) -> Result<Vec<ScorePart>, DbError> {
    const PARTS: &str = "SELECT id, content_kind = 'audio' AS audio, transcript_status, role = 'follow_up_answer' AS follow_up,
        CASE WHEN content_kind = 'audio' THEN transcript ELSE body END AS text
        FROM messaging_messages WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
        AND session_id = $3 AND question_id = $4 AND counted AND role IN ('answer', 'follow_up_answer')
        ORDER BY turn, created_at, id";
    Ok(sqlx::query_as(&tenant_sql(PARTS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(question)
        .fetch_all(tx.conn())
        .await?)
}

pub(crate) async fn set_follow_up(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    pending: bool,
) -> Result<(), DbError> {
    const UPDATE: &str = "UPDATE messaging_sessions SET follow_up_pending = $4
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
    sqlx::query(&tenant_sql(UPDATE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(pending)
        .execute(tx.conn())
        .await?;
    Ok(())
}
