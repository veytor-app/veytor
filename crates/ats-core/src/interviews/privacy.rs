//! Candidate data for recorded interviews (spec §7.8). Scheduling owns the separate
//! `interviews` export member. No raw speaker labels or object keys enter either export.

use serde_json::Value;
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

const EXPORT: &str = "
SELECT jsonb_build_object(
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
    ), '[]'::jsonb))
FROM interviews i
WHERE /*tenant*/i.organization_id = $1 AND i.business_unit_id = $2 AND i.candidate_id = $3
ORDER BY i.created_at, i.id";

const LOCK: &str = "
SELECT id, recording_object_key FROM interviews
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND status <> 'purged'
ORDER BY id FOR UPDATE";

const PURGE: &str = "
UPDATE interviews SET status = 'purged', purged_at = $4::text::timestamptz,
    uploaded_cues_json = NULL, speaker_roles = NULL, transcript_segments_json = NULL,
    transcript_source = NULL, duration_ms = NULL, recording_object_key = NULL,
    recording_content_kind = NULL, recording_size_bytes = NULL, recording_sha256 = NULL,
    recording_uploaded_at = NULL
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND status <> 'purged'";

/// The caller holds the candidate lock. Return the keys to the erasure outbox while
/// preserving the interview rows for counts.
pub(crate) async fn purge(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
) -> Result<Vec<ObjectKey>, DbError> {
    let org = tx.organization_id().as_uuid();
    let unit = candidate.business_unit_id.as_uuid();
    let id = candidate.candidate_id.as_uuid();
    let rows: Vec<(Uuid, Option<String>)> = sqlx::query_as(&tenant_sql(LOCK))
        .bind(org)
        .bind(unit)
        .bind(id)
        .fetch_all(tx.conn())
        .await?;
    let mut keys = Vec::new();
    for (interview, key) in rows {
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
        .execute(tx.conn())
        .await?;
    Ok(keys)
}

impl CandidateDataProvider for RecordedInterviews {
    fn tables(&self) -> &'static [&'static str] {
        &[
            "interviews",
            "interview_transcript_segments",
            "interview_attempts",
            "interview_turns",
        ]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move {
            let entries: Vec<Value> = sqlx::query_scalar(&tenant_sql(EXPORT))
                .bind(tx.organization_id().as_uuid())
                .bind(candidate.business_unit_id.as_uuid())
                .bind(candidate.candidate_id.as_uuid())
                .fetch_all(tx.conn())
                .await
                .map_err(DbError::from)?;
            Ok(ExportSection::from_iter([(
                "recorded_interviews".into(),
                Value::Array(entries),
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
