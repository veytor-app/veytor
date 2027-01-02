//! Message-level audio state. The caller holds the candidate and session locks before writes.
use std::time::Duration;

use jiff::Timestamp;
use sqlx::FromRow;
use uuid::Uuid;

use super::{micros, tenant_sql};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId};
use crate::messaging::audio::UploadSettings;
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

#[derive(FromRow)]
pub(crate) struct Audio {
    pub media_ref: Option<Vec<u8>>,
    pub media_object_key: Option<String>,
    pub media_upload_state: Option<String>,
    pub media_seconds: Option<i64>,
    pub media_bytes: Option<i32>,
    pub media_sha256: Option<Vec<u8>>,
    pub transcript_status: Option<String>,
    pub in_flight: bool,
    pub withdrawn_before_attempt: bool,
}

pub(crate) async fn read(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    message: Uuid,
) -> Result<Option<Audio>, DbError> {
    const READ: &str = "SELECT media_ref, media_object_key, media_upload_state, media_seconds,
        media_bytes, media_sha256, transcript_status, withdrawn_before_attempt, transcription_deadline IS NOT NULL AS in_flight
        FROM messaging_messages
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND session_id = $3
            AND id = $4 AND counted AND content_kind = 'audio'";
    Ok(sqlx::query_as(&tenant_sql(READ))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(message)
        .fetch_optional(tx.conn())
        .await?)
}

pub(crate) async fn renew(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    token: Uuid,
    needed: Duration,
) -> Result<bool, DbError> {
    const RENEW: &str = "UPDATE messaging_sessions SET turn_claimed_until =
        CASE WHEN turn_claimed_until < clock_timestamp() + $5 * interval '1 second'
         THEN clock_timestamp() + interval '5 minutes' ELSE turn_claimed_until END
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
         AND turn_claim_token = $4 AND turn_claimed_until > clock_timestamp()";
    Ok(sqlx::query(&tenant_sql(RENEW))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(token)
        .bind(needed.as_secs_f64())
        .execute(tx.conn())
        .await?
        .rows_affected()
        == 1)
}

pub(crate) async fn intent(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    key: &ObjectKey,
    upload: UploadSettings,
    seconds: u32,
    bytes: &[u8],
) -> Result<Option<i64>, DbError> {
    const INTENT: &str = "WITH deadline AS MATERIALIZED (
        SELECT clock_timestamp() + $5 * interval '1 second' AS start_by)
        UPDATE messaging_messages SET media_object_key = $4,
        media_upload_state = 'pending', media_upload_start_by = deadline.start_by,
        media_upload_until = greatest(media_upload_until, deadline.start_by + $9 * interval '1 second'),
        media_seconds = $6, media_bytes = $7, media_sha256 = $8, updated_at = clock_timestamp()
        FROM deadline WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
        AND media_ref IS NOT NULL AND media_upload_state IS DISTINCT FROM 'confirmed'
        AND (media_sha256 IS NULL OR media_sha256 = $8)
        RETURNING (extract(epoch FROM media_upload_start_by) * 1000000)::bigint";
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    Ok(sqlx::query_scalar(&tenant_sql(INTENT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .bind(key.as_str())
        .bind(upload.start.as_secs_f64())
        .bind(i64::from(seconds))
        .bind(bytes.len() as i32)
        .bind(digest.as_ref())
        .bind(upload.request.as_secs_f64())
        .fetch_optional(tx.conn())
        .await?)
}

pub(crate) async fn can_start(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    deadline: i64,
) -> Result<bool, DbError> {
    const START: &str = "SELECT EXISTS(SELECT 1 FROM messaging_messages
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
        AND media_upload_state = 'pending' AND media_upload_start_by > clock_timestamp()
        AND (extract(epoch FROM media_upload_start_by) * 1000000)::bigint = $4)";
    Ok(sqlx::query_scalar(&tenant_sql(START))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .bind(deadline)
        .fetch_one(tx.conn())
        .await?)
}

pub(crate) async fn confirm(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    deadline: i64,
) -> Result<bool, DbError> {
    const CONFIRM: &str = "UPDATE messaging_messages SET media_ref = NULL, media_upload_state = 'confirmed',
        media_upload_start_by = NULL, updated_at = clock_timestamp()
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
        AND media_upload_state = 'pending' AND (extract(epoch FROM media_upload_start_by) * 1000000)::bigint = $4";
    Ok(sqlx::query(&tenant_sql(CONFIRM))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .bind(deadline)
        .execute(tx.conn())
        .await?
        .rows_affected()
        == 1)
}

pub(crate) enum Disposal {
    Session(Uuid),
    Candidate(CandidateId),
}

/// The caller clears these confirmed keys in the same transaction. A retry may have
/// confirmed while an older request was still writing. Only disposal arms the final pass.
pub(crate) async fn confirmed_keys(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    scope: Disposal,
    now: Timestamp,
) -> Result<Vec<ObjectKey>, DbError> {
    const KEYS: &str = "SELECT media_object_key,
        (extract(epoch FROM media_upload_until) * 1000000)::bigint
        FROM messaging_messages
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
        AND (candidate_id = $3 OR session_id = $4)
        AND media_upload_state = 'confirmed' ORDER BY id FOR UPDATE";
    let (candidate, session) = match scope {
        Disposal::Candidate(id) => (Some(id.as_uuid()), None),
        Disposal::Session(id) => (None, Some(id)),
    };
    let rows: Vec<(String, Option<i64>)> = sqlx::query_as(&tenant_sql(KEYS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate)
        .bind(session)
        .fetch_all(tx.conn())
        .await?;
    let mut keys = Vec::with_capacity(rows.len());
    for (key, until) in rows {
        let key = ObjectKey::parse_stored(&key)
            .map_err(|_| DbError::Query("invalid screening audio key".into()))?;
        if let Some(at) = until.map(super::from_micros).filter(|at| *at > now) {
            super::object_deletions::schedule(
                tx,
                &super::object_deletions::NewDeletion {
                    object_key: &key,
                    reason: super::object_deletions::DeletionReason::UploadReconcile,
                    erasure_request_id: None,
                    due: super::object_deletions::Due::At(at),
                },
                now,
            )
            .await?;
        }
        keys.push(key);
    }
    Ok(keys)
}

pub(crate) async fn withdraw(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    const WITHDRAW: &str = "UPDATE screening_answer_scores a SET status = 'not_scored',
        reason = 'transcript_withdrawn', score = NULL, criteria_results = NULL
        WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.candidate_id = $3
          AND a.status = 'scored' AND EXISTS (
            SELECT 1 FROM messaging_messages m WHERE m.organization_id = a.organization_id
              AND m.business_unit_id = a.business_unit_id AND m.candidate_id = a.candidate_id
              AND m.session_id = a.session_id AND m.question_id = a.question_id
              AND m.counted AND m.transcript IS NOT NULL)";
    sqlx::query(&tenant_sql(WITHDRAW))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .execute(tx.conn())
        .await?;
    // A queued answer still needs its skip audit, even if consent is granted again.
    const CLEAR: &str =
        "UPDATE messaging_messages SET transcript = NULL,
        withdrawn_before_attempt = transcript_status = 'pending' AND transcription_deadline IS NULL,
        transcript_status = CASE WHEN transcript_status = 'pending' AND transcription_deadline IS NULL
            THEN 'pending' ELSE 'withdrawn' END,
        transcription_deadline = NULL, updated_at = clock_timestamp()
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
        AND transcript_status IN ('done', 'pending')";
    sqlx::query(&tenant_sql(CLEAR))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) async fn finish(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    status: &'static str,
    text: Option<&str>,
) -> Result<(), DbError> {
    const FINISH: &str = "UPDATE messaging_messages SET transcript_status = $4, transcript = $5,
        transcription_deadline = NULL, updated_at = clock_timestamp()
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
        AND transcript_status = 'pending'";
    sqlx::query(&tenant_sql(FINISH))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .bind(status)
        .bind(text)
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) async fn claim(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
) -> Result<Option<i64>, DbError> {
    const CLAIM: &str = "UPDATE messaging_messages SET transcription_deadline = clock_timestamp() + interval '120 seconds'
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
        AND media_upload_state = 'confirmed' AND transcript_status = 'pending' AND transcription_deadline IS NULL AND NOT withdrawn_before_attempt
        RETURNING (extract(epoch FROM transcription_deadline) * 1000000)::bigint";
    Ok(sqlx::query_scalar(&tenant_sql(CLAIM))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .fetch_optional(tx.conn())
        .await?)
}

/// Only an attempt known to have sent nothing may release its own claim.
pub(crate) async fn release_unsent(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    deadline: i64,
) -> Result<(), DbError> {
    const RELEASE: &str = "UPDATE messaging_messages SET transcription_deadline = NULL, updated_at = clock_timestamp()
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
        AND transcript_status = 'pending' AND (extract(epoch FROM transcription_deadline) * 1000000)::bigint = $4";
    sqlx::query(&tenant_sql(RELEASE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .bind(deadline)
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) async fn live(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    remaining: Duration,
) -> Result<bool, DbError> {
    const LIVE: &str = "SELECT EXISTS(SELECT 1 FROM messaging_messages
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
        AND transcription_deadline > clock_timestamp() + $4 * interval '1 second')";
    Ok(sqlx::query_scalar(&tenant_sql(LIVE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .bind(remaining.as_secs_f64())
        .fetch_one(tx.conn())
        .await?)
}

pub(crate) async fn due(
    tx: &mut TenantTx,
    now: Timestamp,
    request: Duration,
    reconcile: Duration,
    limit: i64,
) -> Result<Vec<(Uuid, Uuid)>, DbError> {
    const DUE: &str = "SELECT m.session_id, m.id FROM messaging_messages m
        JOIN messaging_sessions s ON s.organization_id = m.organization_id AND s.id = m.session_id
        WHERE /*tenant*/m.organization_id = $1 AND
        (m.transcription_deadline <= to_timestamp($2::float8 / 1000000)
        OR (m.media_upload_state = 'pending' AND s.ended_at IS NOT NULL
            AND coalesce(m.media_upload_until, m.media_upload_start_by + $3 * interval '1 second') <= to_timestamp($2::float8 / 1000000)
            AND m.updated_at + $4 * interval '1 second' <= to_timestamp($2::float8 / 1000000)))
        ORDER BY m.updated_at, m.id LIMIT $5";
    Ok(sqlx::query_as(&tenant_sql(DUE))
        .bind(tx.organization_id().as_uuid())
        .bind(micros(now))
        .bind(request.as_secs_f64())
        .bind(reconcile.as_secs_f64())
        .bind(limit)
        .fetch_all(tx.conn())
        .await?)
}

pub(crate) async fn expire(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    now: Timestamp,
) -> Result<(), DbError> {
    const EXPIRE: &str =
        "UPDATE messaging_messages SET transcript_status = 'failed', transcription_deadline = NULL
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
        AND transcription_deadline <= to_timestamp($4::float8 / 1000000)";
    sqlx::query(&tenant_sql(EXPIRE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) enum Cleanup {
    Settled(i64),
    Sweep { request: Duration, grace: Duration },
}

pub(crate) async fn remove_pending(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
    now: Timestamp,
    condition: Cleanup,
) -> Result<Option<(ObjectKey, Option<Timestamp>)>, DbError> {
    const REMOVE: &str = "WITH pending AS (
        SELECT id, media_object_key, media_upload_until FROM messaging_messages
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
        AND media_upload_state = 'pending' AND
          (CASE WHEN $7::bigint IS NOT NULL THEN (extract(epoch FROM media_upload_start_by) * 1000000)::bigint = $7
           ELSE coalesce(media_upload_until, media_upload_start_by + $5 * interval '1 second') <= to_timestamp($4::float8 / 1000000)
           AND updated_at + $6 * interval '1 second' <= to_timestamp($4::float8 / 1000000) END)
        FOR UPDATE)
        UPDATE messaging_messages m SET media_object_key = NULL, media_upload_state = NULL,
        media_upload_start_by = NULL, media_upload_until = NULL, media_sha256 = NULL, media_bytes = NULL, media_seconds = NULL,
        media_ref = NULL, transcript_status = CASE WHEN transcript_status = 'pending' THEN 'failed' ELSE transcript_status END
        FROM pending WHERE m.organization_id = $1 AND m.business_unit_id = $2 AND m.id = pending.id
        RETURNING pending.media_object_key, (extract(epoch FROM pending.media_upload_until) * 1000000)::bigint";
    let (request, grace, deadline) = match condition {
        Cleanup::Settled(deadline) => (None, None, Some(deadline)),
        Cleanup::Sweep { request, grace } => {
            (Some(request.as_secs_f64()), Some(grace.as_secs_f64()), None)
        }
    };
    let key: Option<(String, Option<i64>)> = sqlx::query_as(&tenant_sql(REMOVE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .bind(micros(now))
        .bind(request)
        .bind(grace)
        .bind(deadline)
        .fetch_optional(tx.conn())
        .await?;
    key.map(|(key, until)| {
        ObjectKey::parse_stored(&key)
            .map(|key| (key, until.map(super::from_micros)))
            .map_err(|_| DbError::Query("invalid screening audio key".into()))
    })
    .transpose()
}

pub(crate) async fn failed_download(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    message: Uuid,
) -> Result<(), DbError> {
    const FAILED: &str = "UPDATE messaging_messages SET media_ref = NULL,
        transcript_status = CASE WHEN transcript_status = 'pending' THEN 'failed' ELSE transcript_status END
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";
    sqlx::query(&tenant_sql(FAILED))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(message)
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) async fn stop(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    now: Timestamp,
) -> Result<(), DbError> {
    const STOP: &str = "UPDATE messaging_messages SET media_ref = NULL, transcript = NULL,
        transcript_status = 'failed', transcription_deadline = NULL, media_object_key = NULL,
        media_upload_state = NULL, media_upload_until = NULL, media_sha256 = NULL, media_seconds = NULL, media_bytes = NULL
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND session_id = $3
        AND media_upload_state IS DISTINCT FROM 'pending' AND content_kind = 'audio' AND transcript_status IS NOT NULL";
    let keys = confirmed_keys(tx, unit, Disposal::Session(session), now).await?;
    sqlx::query(&tenant_sql(STOP))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .execute(tx.conn())
        .await?;
    for key in keys {
        super::object_deletions::schedule(
            tx,
            &super::object_deletions::NewDeletion {
                object_key: &key,
                reason: super::object_deletions::DeletionReason::Disposed,
                erasure_request_id: None,
                due: super::object_deletions::Due::AtOnce,
            },
            now,
        )
        .await?;
    }
    Ok(())
}

/// Persist the winning stream's IDs without consulting the live message set.
pub(crate) async fn record_export(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    request: Uuid,
    messages: &[Uuid],
) -> Result<(), DbError> {
    if messages.is_empty() {
        return Ok(());
    }
    const INSERT: &str = "INSERT INTO screening_audio_exports
        (organization_id, business_unit_id, candidate_id, request_id, message_id)
        SELECT r.organization_id, r.business_unit_id, r.candidate_id, r.id, ids.message_id
        FROM privacy_requests r CROSS JOIN unnest($5::uuid[]) AS ids(message_id)
        WHERE /*tenant*/r.organization_id = $1 AND r.business_unit_id = $2
          AND r.candidate_id = $3 AND r.id = $4 AND r.kind = 'export' AND r.status = 'completed'";
    let inserted = sqlx::query(&tenant_sql(INSERT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(request)
        .bind(messages)
        .execute(tx.conn())
        .await?;
    if inserted.rows_affected() != messages.len() as u64 {
        return Err(DbError::Query("missing completed screening export".into()));
    }
    Ok(())
}

/// The original membership intersected with the recordings still visible now.
/// The caller holds the candidate lock. An absent set, including a legacy request, is empty.
pub(crate) async fn exported(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    request: Uuid,
) -> Result<Vec<Uuid>, DbError> {
    const MEMBERS: &str = "SELECT e.message_id
        FROM screening_audio_exports e
        JOIN messaging_messages m
          ON (m.organization_id, m.business_unit_id, m.candidate_id, m.id) =
             (e.organization_id, e.business_unit_id, e.candidate_id, e.message_id)
        JOIN messaging_sessions s
          ON (s.organization_id, s.business_unit_id, s.candidate_id, s.id) =
             (m.organization_id, m.business_unit_id, m.candidate_id, m.session_id)
        WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2
          AND e.candidate_id = $3 AND e.request_id = $4
          AND s.recipient_unverified_at IS NULL AND m.content_kind = 'audio'
          AND m.media_upload_state = 'confirmed' AND m.media_object_key IS NOT NULL
        ORDER BY e.message_id";
    Ok(sqlx::query_scalar(&tenant_sql(MEMBERS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(request)
        .fetch_all(tx.conn())
        .await?)
}

/// Metadata only for the already authorized intersection, never a storage reference.
pub(crate) async fn recordings(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    ids: &[Uuid],
) -> Result<Vec<crate::messaging::audio::Recording>, DbError> {
    const QUERY: &str = "SELECT m.id AS message_id, m.session_id, m.media_seconds AS seconds,
        m.media_bytes AS bytes, encode(m.media_sha256, 'hex') AS sha256
        FROM messaging_messages m
        JOIN messaging_sessions s ON (s.organization_id, s.business_unit_id, s.candidate_id, s.id)
          = (m.organization_id, m.business_unit_id, m.candidate_id, m.session_id)
        WHERE /*tenant*/m.organization_id = $1 AND m.business_unit_id = $2 AND m.candidate_id = $3
          AND m.id = ANY($4) AND m.counted AND m.content_kind = 'audio'
          AND m.media_upload_state = 'confirmed' AND m.media_object_key IS NOT NULL
          AND s.recipient_unverified_at IS NULL AND s.status <> 'opted_out'
        ORDER BY m.id";
    Ok(sqlx::query_as(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(ids)
        .fetch_all(tx.conn())
        .await?)
}
