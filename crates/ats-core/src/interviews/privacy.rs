//! Candidate data for recorded interviews (spec §7.8). Scheduling owns the separate
//! `interviews` export member. No raw speaker labels or object keys enter either export.

use crate::ai::Clock;
use crate::config::DatabaseSettings;
use crate::country_packs::Purpose;
use crate::ids::{BusinessUnitId, CandidateId, ConsentId, OrganizationId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::privacy::consents::ConsentAction;
use crate::repo::{
    self,
    object_deletions::{self, DeletionReason, Due, NewDeletion},
};
use crate::tenancy::TenantScope;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use std::sync::Arc;
use underway::job::{Job, To};
use uuid::Uuid;

use crate::db::DbError;
use crate::privacy::ExportAudience;
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::tenant_sql;
use crate::storage::{BoxFuture, ObjectKey};
use crate::tenancy::TenantTx;

pub(crate) struct RecordedInterviews;
pub(crate) static PROVIDER: RecordedInterviews = RecordedInterviews;

// A withdrawal permanently cuts off the preceding grants. Invitations may predate
// consent, so their boundary is their creation time until a room binds a grant.
macro_rules! before_withdrawal {
    ($query:literal) => {
        concat!($query, " AND NOT EXISTS (
            SELECT 1 FROM privacy_consents w
            WHERE w.organization_id = i.organization_id AND w.business_unit_id = i.business_unit_id
              AND w.candidate_id = i.candidate_id AND w.purpose = 'interview_recording'
              AND w.action = 'withdrawn' AND w.occurred_at >= COALESCE(i.creation_grant_at, i.created_at)
        )")
    };
}
pub(super) use before_withdrawal;

const EXPORT: &str = concat!(before_withdrawal!("
SELECT i.application_id, i.stage_id, i.interviewer_user_id, s.id AS synthesis_id,
       jsonb_build_object(
    'synthesis', CASE WHEN s.id IS NOT NULL THEN jsonb_build_object('id',s.id,'status',s.status) END,
    'id', i.id, 'kind', i.kind, 'status', i.status, 'created_at', i.created_at,
    'completed_at', i.completed_at, 'transcript', i.transcript_segments_json,
    'recording', CASE WHEN i.recording_object_key IS NOT NULL THEN
        jsonb_build_object('content_type', i.recording_content_kind, 'size_bytes', i.recording_size_bytes,
                           'duration_ms', i.duration_ms, 'sha256', encode(i.recording_sha256, 'hex')) END,
    'attempts', COALESCE((
        SELECT jsonb_agg(jsonb_build_object('mode', a.mode, 'number', a.number, 'status', a.status,
                    'started_at', a.started_at, 'ended_at', a.ended_at) ORDER BY a.started_at, a.id)
        FROM interview_attempts a
        WHERE a.organization_id = i.organization_id AND a.business_unit_id = i.business_unit_id
          AND a.interview_id = i.id
    ), '[]'::jsonb)) AS entry
FROM interviews i
LEFT JOIN interview_syntheses s ON s.organization_id = i.organization_id
  AND s.business_unit_id = i.business_unit_id AND s.interview_id = i.id
WHERE /*tenant*/i.organization_id = $1 AND i.business_unit_id = $2 AND i.candidate_id = $3
"), " ORDER BY i.created_at, i.id");

const LOCK: &str = "
SELECT id, recording_object_key FROM interviews
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND status <> 'purged' AND ($4::float8 IS NULL OR COALESCE(creation_grant_at, created_at) <= to_timestamp($4::float8 / 1000000))
ORDER BY id FOR UPDATE";

const PURGE: &str = "
UPDATE interviews SET status = 'purged', purged_at = $4::text::timestamptz,
    uploaded_cues_json = NULL, speaker_roles = NULL, transcript_segments_json = NULL,
    transcript_source = NULL, duration_ms = NULL, recording_object_key = NULL,
    recording_content_kind = NULL, recording_size_bytes = NULL, recording_sha256 = NULL,
    recording_uploaded_at = NULL
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND status <> 'purged' AND ($5::float8 IS NULL OR COALESCE(creation_grant_at, created_at) <= to_timestamp($5::float8 / 1000000))";

/// The caller holds the candidate lock. Return the keys to the erasure outbox while
/// preserving the interview rows for counts.
pub(crate) async fn purge(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
) -> Result<Vec<ObjectKey>, DbError> {
    purge_through(tx, candidate, None).await
}

async fn purge_through(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    cutoff: Option<Timestamp>,
) -> Result<Vec<ObjectKey>, DbError> {
    let cutoff = cutoff.map(repo::micros);
    let org = tx.organization_id().as_uuid();
    let unit = candidate.business_unit_id.as_uuid();
    let id = candidate.candidate_id.as_uuid();
    let rows: Vec<(Uuid, Option<String>)> = sqlx::query_as(&tenant_sql(LOCK))
        .bind(org)
        .bind(unit)
        .bind(id)
        .bind(cutoff)
        .fetch_all(tx.conn())
        .await?;
    let mut keys = Vec::new();
    let mut events = Vec::with_capacity(rows.len());
    for (interview, key) in rows {
        events.push(NewAuditEntry {
            business_unit_id: Some(candidate.business_unit_id),
            actor: Actor::System,
            subject: Subject::Candidate(candidate.candidate_id),
            event: AuditEvent::InterviewPurged {
                interview_id: crate::ids::InterviewId::from_uuid(interview),
            },
            trace_id: None,
            occurred_at: candidate.at,
        });
        let children = super::transcripts::remove_children(tx, unit, interview).await?;
        for key in children.into_iter().chain([key]).flatten() {
            keys.push(
                ObjectKey::parse_stored(&key).map_err(|error| DbError::Query(Box::new(error)))?,
            );
        }
    }
    sqlx::query(&tenant_sql(PURGE))
        .bind(org)
        .bind(unit)
        .bind(id)
        .bind(candidate.at.to_string())
        .bind(cutoff)
        .execute(tx.conn())
        .await?;
    if !events.is_empty() {
        repo::audit_logs::append_all(tx, &events).await?;
    }
    Ok(keys)
}

/// A withdrawal applies to interviews created through that ledger event, even if
/// the candidate grants consent again before the worker runs.
pub const PURGE_CONSENT_JOB: &str = "interviews.purge_consent";

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PurgeConsent {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub candidate_id: Uuid,
    pub withdrawal_id: Uuid,
}

pub(crate) async fn enqueue_purge(
    tx: &mut TenantTx,
    record: &crate::privacy::consents::ConsentRecord,
) -> Result<(), DbError> {
    let input = PurgeConsent {
        organization_id: tx.organization_id().as_uuid(),
        business_unit_id: record.business_unit_id.as_uuid(),
        candidate_id: record.candidate_id.as_uuid(),
        withdrawal_id: record.id.as_uuid(),
    };
    crate::talent::queue::enqueue(
        tx.conn(),
        PURGE_CONSENT_JOB,
        &input,
        std::time::Duration::ZERO,
    )
    .await
}

pub async fn purge_consent(
    pool: &PgPool,
    input: PurgeConsent,
    now: Timestamp,
) -> Result<(), DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
    let mut tx =
        TenantTx::begin_guarded(pool, &scope, DatabaseSettings::DEFAULT_LOCK_TIMEOUT).await?;
    let unit = BusinessUnitId::from_uuid(input.business_unit_id);
    let id = CandidateId::from_uuid(input.candidate_id);
    if repo::candidates::get_for_update(&mut tx, unit, id)
        .await?
        .is_none()
    {
        return tx.commit().await;
    }
    let withdrawal =
        repo::privacy_consents::get(&mut tx, unit, id, ConsentId::from_uuid(input.withdrawal_id))
            .await?;
    if let Some(record) = withdrawal.filter(|row| {
        row.purpose == Purpose::InterviewRecording && row.action == ConsentAction::Withdrawn
    }) {
        let candidate = CandidateRef {
            business_unit_id: unit,
            candidate_id: id,
            at: now,
        };
        for key in purge_through(&mut tx, &candidate, Some(record.occurred_at)).await? {
            object_deletions::schedule(
                &mut tx,
                &NewDeletion {
                    object_key: &key,
                    reason: DeletionReason::Disposed,
                    erasure_request_id: None,
                    due: Due::AtOnce,
                },
                now,
            )
            .await
            .map_err(|error| DbError::Query(Box::new(error)))?;
        }
    }
    tx.commit().await
}

pub async fn purge_consent_job(
    pool: PgPool,
    clock: Arc<dyn Clock>,
) -> Result<Job<PurgeConsent, ()>, underway::job::Error> {
    let step_pool = pool.clone();
    Job::builder()
        .step(move |_cx, input: PurgeConsent| {
            let (pool, clock) = (step_pool.clone(), clock.clone());
            async move {
                purge_consent(&pool, input, clock.now())
                    .await
                    .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                To::done()
            }
        })
        .name(PURGE_CONSENT_JOB)
        .pool(pool)
        .build()
        .await
}

#[derive(sqlx::FromRow)]
struct ExportRow {
    entry: Value,
    application_id: Uuid,
    stage_id: Uuid,
    interviewer_user_id: Option<Uuid>,
    synthesis_id: Option<Uuid>,
}

async fn export_syntheses(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    audience: &ExportAudience,
    entries: &mut [ExportRow],
) -> Result<(), PrivacyError> {
    use super::access::{Access, Visibility, own_panel, visible_for};
    use crate::auth::permissions::UnitPermission;
    let unit = candidate.business_unit_id;
    let staff = match audience {
        ExportAudience::Candidate(_) => None,
        ExportAudience::Staff(principal) => {
            if principal.organization_id() != tx.organization_id() {
                return Err(PrivacyError::NotFound);
            }
            let permissions = crate::scorecards::user_permissions(tx, principal.user_id()).await?;
            let read = permissions.is_some_and(|p| p.has_in(unit, UnitPermission::InterviewsRead));
            Some(Access {
                unit,
                user: principal.user_id(),
                read,
                manage: false,
            })
        }
    };
    for row in entries {
        let Some(id) = row.synthesis_id else { continue };
        let full = match staff {
            None => true,
            Some(access) if access.read => {
                let panel = own_panel(tx, access, row.application_id)
                    .await
                    .map_err(|e| DbError::Query(Box::new(e)))?;
                let status = panel.into_iter().find_map(|(stage, status)| {
                    (stage.as_uuid() == row.stage_id).then_some(status)
                });
                visible_for(access, row.interviewer_user_id, status) == Visibility::Full
            }
            Some(_) => false,
        };
        if full {
            let items: Option<Value> = sqlx::query_scalar(&tenant_sql(
                "
                SELECT items FROM interview_syntheses WHERE /*tenant*/organization_id = $1
                AND business_unit_id = $2 AND id = $3",
            ))
            .bind(tx.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(id)
            .fetch_one(tx.conn())
            .await
            .map_err(DbError::from)?;
            row.entry["synthesis"]["items"] = items.unwrap_or(Value::Null);
        }
    }
    Ok(())
}

impl CandidateDataProvider for RecordedInterviews {
    fn tables(&self) -> &'static [&'static str] {
        &[
            "interviews",
            "interview_transcript_segments",
            "interview_attempts",
            "interview_turns",
            "interview_syntheses",
        ]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let mut entries: Vec<ExportRow> = sqlx::query_as(&tenant_sql(EXPORT))
                .bind(tx.organization_id().as_uuid())
                .bind(candidate.business_unit_id.as_uuid())
                .bind(candidate.candidate_id.as_uuid())
                .fetch_all(tx.conn())
                .await
                .map_err(DbError::from)?;
            export_syntheses(tx, candidate, audience, &mut entries).await?;
            Ok(ExportSection::from_iter([(
                "recorded_interviews".into(),
                Value::Array(entries.into_iter().map(|row| row.entry).collect()),
            )]))
        })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move { Ok(purge(tx, candidate).await?) })
    }
}
