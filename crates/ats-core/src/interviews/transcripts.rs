//! Human interview uploads and corrections, in the caller's guarded tenant transaction.

use jiff::Timestamp;
use serde::Serialize;
use sqlx::types::Json;
use uuid::Uuid;

use super::{
    InterviewKind, InterviewStatus, Segment, Speaker, SpeakerRole, search, speakers, webvtt::Cue,
};
use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::ids::{
    ApplicationId, BusinessUnitId, CandidateId, InterviewId, JobId, PipelineStageId, UserId,
};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::privacy::guard::{ConsentError, require_active_consent_at};
use crate::repo::{self, tenant_sql};
use crate::tenancy::TenantTx;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("interview not found")]
    NotFound,
    #[error("forbidden")]
    Forbidden,
    #[error("synthesis-unavailable")]
    SynthesisUnavailable(&'static str),
    #[error("interview-state-conflict")]
    State,
    #[error("interview-state-conflict")]
    NoTranscript(InterviewStatus),
    #[error(transparent)]
    Consent(#[from] ConsentError),
    #[error(transparent)]
    Speakers(#[from] speakers::Error),
    #[error(transparent)]
    Search(#[from] search::Error),
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

pub use super::access::Access;
use super::access::{Visibility, authorize, own_panel, visible_for};

pub struct Upload {
    pub application: ApplicationId,
    pub stage: PipelineStageId,
    pub interviewer: UserId,
    pub cues: Vec<Cue>,
}

pub(super) async fn guard_write(
    tx: &mut TenantTx,
    access: Access,
    application: Uuid,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<(CandidateId, JobId, crate::ids::ConsentId), Error> {
    let candidate = repo::applications::candidate_of(tx, access.unit, application)
        .await?
        .ok_or(Error::NotFound)?;
    let proof = require_active_consent_at(
        tx,
        access.unit,
        candidate,
        Purpose::InterviewRecording,
        clock,
    )
    .await?;
    // Panel changes lock the same application after the candidate.
    let row = repo::applications::lock_for_interview(tx, access.unit, application)
        .await?
        .ok_or(Error::NotFound)?;
    if row.candidate_id != candidate.as_uuid() {
        return Err(Error::NotFound);
    }
    Ok((candidate, JobId::from_uuid(row.job_id), proof.consent_id()))
}

pub(super) async fn audit(
    tx: &mut TenantTx,
    access: Access,
    candidate: CandidateId,
    event: AuditEvent,
    at: Timestamp,
) -> Result<(), Error> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(access.unit),
            actor: Actor::User(access.user),
            subject: Subject::Candidate(candidate),
            event,
            trace_id: None,
            occurred_at: at,
        },
    )
    .await?;
    Ok(())
}

pub async fn create(
    tx: &mut TenantTx,
    access: Access,
    upload: &Upload,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<InterviewId, Error> {
    let application = upload.application.as_uuid();
    let stage = upload.stage.as_uuid();
    let interviewer = upload.interviewer.as_uuid();
    authorize(tx, access, application, stage, Some(interviewer), true).await?;
    let (candidate, job, grant) = guard_write(tx, access, application, clock).await?;
    authorize(tx, access, application, stage, Some(interviewer), true).await?;
    if repo::pipeline::get_stage(tx, access.unit, job, stage)
        .await?
        .is_none()
        || repo::users::get(tx, upload.interviewer).await?.is_none()
    {
        return Err(Error::NotFound);
    }
    let id = InterviewId::new();
    let locale = repo::candidates::get(tx, access.unit, candidate)
        .await?
        .ok_or(Error::NotFound)?
        .locale;
    let now = clock();
    let duration = upload
        .cues
        .iter()
        .map(|cue| cue.end_ms)
        .max()
        .ok_or(Error::State)?;
    sqlx::query(
        "INSERT INTO interviews
        (organization_id, business_unit_id, id, job_id, application_id, candidate_id, stage_id,
         kind, status, locale, interviewer_user_id, created_by, uploaded_cues_json,
         duration_ms, created_at, creation_grant_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, 'human_with_ai_copilot', 'awaiting_speakers',
                $8, $9, $10, $11, $12, to_timestamp($13::float8 / 1000000),
                (SELECT occurred_at FROM privacy_consents WHERE organization_id = $1
                 AND business_unit_id = $2 AND candidate_id = $6 AND id = $14))",
    )
    .bind(tx.organization_id().as_uuid())
    .bind(access.unit.as_uuid())
    .bind(id.as_uuid())
    .bind(job.as_uuid())
    .bind(application)
    .bind(candidate.as_uuid())
    .bind(stage)
    .bind(locale.as_str())
    .bind(interviewer)
    .bind(access.user.as_uuid())
    .bind(Json(super::webvtt::encode(&upload.cues)))
    .bind(duration as i32)
    .bind(repo::micros(now))
    .bind(grant.as_uuid())
    .execute(tx.conn())
    .await?;
    audit(
        tx,
        access,
        candidate,
        AuditEvent::InterviewCreated { interview_id: id },
        now,
    )
    .await?;
    Ok(id)
}

#[derive(sqlx::FromRow)]
pub(super) struct InterviewRow {
    pub(super) application_id: Uuid,
    stage_id: Uuid,
    interviewer_user_id: Option<Uuid>,
}

const INTERVIEW: &str = super::privacy::before_withdrawal!(
    "
SELECT application_id, stage_id, interviewer_user_id
FROM interviews i
WHERE /*tenant*/i.organization_id = $1 AND i.business_unit_id = $2 AND i.id = $3
  AND i.status <> 'purged'"
);

pub(super) struct AuthorizedInterview {
    pub(super) visibility: Visibility,
    pub(super) row: InterviewRow,
    id: InterviewId,
    access: Access,
}

pub(super) async fn load(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
    write: bool,
) -> Result<AuthorizedInterview, Error> {
    let row: InterviewRow = sqlx::query_as(&tenant_sql(INTERVIEW))
        .bind(tx.organization_id().as_uuid())
        .bind(access.unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .ok_or(Error::NotFound)?;
    let visibility = authorize(
        tx,
        access,
        row.application_id,
        row.stage_id,
        row.interviewer_user_id,
        write,
    )
    .await?;
    Ok(AuthorizedInterview {
        row,
        id,
        access,
        visibility,
    })
}

/// Check the target before returning any error about the submitted speaker map.
pub async fn require_speaker_write(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
) -> Result<(), Error> {
    load(tx, access, id, true).await?;
    Ok(())
}

#[derive(Serialize)]
struct Assignment<'a> {
    label: &'a str,
    role: SpeakerRole,
}

#[derive(sqlx::FromRow)]
pub struct Metadata {
    pub id: Uuid,
    pub application_id: Uuid,
    pub stage_id: Uuid,
    pub kind: Json<InterviewKind>,
    pub status: Json<InterviewStatus>,
    pub locale: String,
    pub interviewer_user_id: Option<Uuid>,
    pub interviewer_name: Option<String>,
    pub duration_ms: Option<i32>,
    pub has_transcript: bool,
    pub recording_content_kind: Option<String>,
    pub recording_size_bytes: Option<i64>,
    pub practice_attempts_used: i16,
    pub official_attempts_used: i16,
    pub max_practice_attempts: i16,
    pub max_official_attempts: i16,
    pub expires_at: Option<String>,
    pub opted_out_at: Option<String>,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub speaker_labels: Json<Vec<Label>>,
    pub synthesis: Option<Json<super::synthesis::SynthesisRef>>,
}

#[derive(serde::Deserialize)]
pub struct Label {
    pub label: String,
    #[serde(default)]
    pub role: Option<SpeakerRole>,
}

// Only individual reads need labels. Do not fetch the transcript for the application list.
const METADATA: &str = concat!(super::privacy::before_withdrawal!("
SELECT i.id, i.application_id, i.stage_id, to_jsonb(i.kind) AS kind, to_jsonb(i.status) AS status,
       i.locale, i.interviewer_user_id, u.display_name AS interviewer_name, i.duration_ms,
       i.transcript_segments_json IS NOT NULL AS has_transcript, i.recording_content_kind,
       i.recording_size_bytes, i.practice_attempts_used, i.official_attempts_used,
       i.max_practice_attempts, i.max_official_attempts, to_jsonb(i.expires_at) #>> '{}' AS expires_at,
       to_jsonb(i.opted_out_at) #>> '{}' AS opted_out_at, to_jsonb(i.created_at) #>> '{}' AS created_at,
       to_jsonb(i.completed_at) #>> '{}' AS completed_at,
       (SELECT jsonb_build_object('id',s.id,'status',s.status) FROM interview_syntheses s
        WHERE s.organization_id = i.organization_id AND s.business_unit_id = i.business_unit_id AND s.interview_id = i.id) AS synthesis,
       CASE WHEN $3::uuid IS NULL THEN '[]'::jsonb ELSE COALESCE(i.speaker_roles, (
           SELECT jsonb_agg(jsonb_build_object('label', label) ORDER BY first_cue)
           FROM (
               SELECT cue->>'label' AS label, min(position) AS first_cue
               FROM jsonb_array_elements(i.uploaded_cues_json) WITH ORDINALITY AS c(cue, position)
               WHERE cue->>'label' IS NOT NULL GROUP BY cue->>'label'
           ) labels
       ), '[]'::jsonb) END AS speaker_labels
FROM interviews i
LEFT JOIN users u ON u.organization_id = i.organization_id AND u.id = i.interviewer_user_id
WHERE /*tenant*/i.organization_id = $1 AND i.business_unit_id = $2 AND i.status <> 'purged'
  AND ($3::uuid IS NULL OR i.id = $3) AND ($4::uuid IS NULL OR i.application_id = $4)
"), " ORDER BY i.created_at DESC, i.id DESC");

async fn metadata(
    tx: &mut TenantTx,
    access: Access,
    id: Option<InterviewId>,
    application: Option<ApplicationId>,
) -> Result<Vec<Metadata>, Error> {
    Ok(sqlx::query_as(&tenant_sql(METADATA))
        .bind(tx.organization_id().as_uuid())
        .bind(access.unit.as_uuid())
        .bind(id.map(InterviewId::as_uuid))
        .bind(application.map(ApplicationId::as_uuid))
        .fetch_all(tx.conn())
        .await?)
}

pub async fn get(tx: &mut TenantTx, access: Access, id: InterviewId) -> Result<Metadata, Error> {
    let authorized = load(tx, access, id, false).await?;
    metadata(tx, authorized.access, Some(authorized.id), None)
        .await?
        .pop()
        .ok_or(Error::NotFound)
}

/// Resolve the scoped application before reading an upload body. The write
/// transaction checks it again under the candidate and application locks.
pub async fn require_application(
    tx: &mut TenantTx,
    access: Access,
    application: ApplicationId,
) -> Result<(), Error> {
    application_candidate(tx, access, application).await?;
    Ok(())
}

/// The candidate of an application of the access's unit.
pub async fn application_candidate(
    tx: &mut TenantTx,
    access: Access,
    application: ApplicationId,
) -> Result<CandidateId, Error> {
    repo::applications::candidate_of(tx, access.unit, application.as_uuid())
        .await?
        .ok_or(Error::NotFound)
}

pub async fn list(
    tx: &mut TenantTx,
    access: Access,
    application: ApplicationId,
) -> Result<Vec<Metadata>, Error> {
    require_application(tx, access, application).await?;
    let panel = own_panel(tx, access, application.as_uuid()).await?;
    // The list also says the candidate's consent state, so an empty one is not for everyone.
    if !access.read && !access.manage && panel.is_empty() {
        return Err(Error::Forbidden);
    }
    let mut rows = metadata(tx, access, None, Some(application)).await?;
    rows.retain(|row| {
        let status = panel
            .iter()
            .find_map(|(stage, status)| (stage.as_uuid() == row.stage_id).then_some(*status));
        visible_for(access, row.interviewer_user_id, status) != Visibility::None
    });
    Ok(rows)
}

const LOCK_CUES: &str = "
SELECT uploaded_cues_json FROM interviews
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND status IN ('awaiting_speakers', 'ready')
FOR UPDATE";

const SET_ROLES: &str = "
UPDATE interviews SET speaker_roles = $4, transcript_segments_json = $5,
    transcript_source = 'webvtt', status = 'ready'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const REPLACE_INDEX: &str = "
INSERT INTO interview_transcript_segments
    (organization_id, business_unit_id, interview_id, segment_id, speaker, start_ms, end_ms, text, search_vector)
SELECT $1, $2, $3, s.segment_id, s.speaker, s.start_ms, s.end_ms, s.text, array_to_tsvector(s.words)
FROM jsonb_to_recordset($4) AS s(segment_id integer, speaker text, start_ms integer,
    end_ms integer, text text, words text[])
ON CONFLICT (interview_id, segment_id) DO UPDATE
SET speaker = EXCLUDED.speaker, start_ms = EXCLUDED.start_ms, end_ms = EXCLUDED.end_ms,
    text = EXCLUDED.text, search_vector = EXCLUDED.search_vector
WHERE /*tenant*/interview_transcript_segments.organization_id = $1
  AND interview_transcript_segments.business_unit_id = $2";

#[derive(Serialize)]
struct IndexedSegment<'a> {
    segment_id: u32,
    speaker: Speaker,
    start_ms: u32,
    end_ms: u32,
    text: &'a str,
    words: Vec<String>,
}

pub async fn set_roles(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
    roles: &[(&str, SpeakerRole)],
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<(), Error> {
    let row = load(tx, access, id, true).await?.row;
    let (candidate, _, _) = guard_write(tx, access, row.application_id, clock).await?;
    // A withdrawal may have committed while we waited for the candidate lock.
    load(tx, access, id, true).await?;
    let Json(cues): Json<Vec<super::webvtt::StoredCue>> =
        sqlx::query_scalar(&tenant_sql(LOCK_CUES))
            .bind(tx.organization_id().as_uuid())
            .bind(access.unit.as_uuid())
            .bind(id.as_uuid())
            .fetch_optional(tx.conn())
            .await?
            .ok_or(Error::State)?;
    let segments = speakers::assign(&super::webvtt::decode(cues)?, roles)?;
    super::synthesis::invalidate(tx, access.unit.as_uuid(), id.as_uuid()).await?;
    let assignments: Vec<_> = roles
        .iter()
        .map(|&(label, role)| Assignment { label, role })
        .collect();
    sqlx::query(&tenant_sql(SET_ROLES))
        .bind(tx.organization_id().as_uuid())
        .bind(access.unit.as_uuid())
        .bind(id.as_uuid())
        .bind(Json(assignments))
        .bind(Json(&segments))
        .execute(tx.conn())
        .await?;
    // The original cues are immutable. A correction rewrites exactly the same segment IDs.
    index_segments(tx, access.unit, id, &segments).await?;
    super::synthesis::enqueue(tx, access.unit, id, clock).await?;
    audit(
        tx,
        access,
        candidate,
        AuditEvent::InterviewSpeakersSet { interview_id: id },
        clock(),
    )
    .await
}

const MATCHES: &str = "
SELECT segment_id FROM interview_transcript_segments
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND interview_id = $3
  AND search_vector @@ $4::tsquery
ORDER BY start_ms, segment_id";

const DELETE_TURNS: &str = "
DELETE FROM interview_turns t USING interview_attempts a
WHERE /*tenant*/t.organization_id = $1 AND t.business_unit_id = $2
  AND a.organization_id = t.organization_id AND a.business_unit_id = t.business_unit_id
  AND a.id = t.attempt_id AND a.interview_id = $3";
const DELETE_ATTEMPTS: &str = "
DELETE FROM interview_attempts
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND interview_id = $3
RETURNING recording_object_key";
const DELETE_SEGMENTS: &str = "
DELETE FROM interview_transcript_segments
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND interview_id = $3";
const DELETE_INTERVIEW: &str = "
DELETE FROM interviews
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
RETURNING recording_object_key";

pub(super) async fn remove_children(
    tx: &mut TenantTx,
    unit: Uuid,
    interview: Uuid,
) -> Result<Vec<Option<String>>, DbError> {
    let org = tx.organization_id().as_uuid();
    super::synthesis::invalidate(tx, unit, interview).await?;
    for sql in [DELETE_TURNS, DELETE_SEGMENTS] {
        sqlx::query(&tenant_sql(sql))
            .bind(org)
            .bind(unit)
            .bind(interview)
            .execute(tx.conn())
            .await?;
    }
    Ok(sqlx::query_scalar(&tenant_sql(DELETE_ATTEMPTS))
        .bind(org)
        .bind(unit)
        .bind(interview)
        .fetch_all(tx.conn())
        .await?)
}

/// Deletion must also work after consent is withdrawn. Serialize it against erasure
/// and attachment in candidate, application, interview order.
pub async fn delete(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
    now: Timestamp,
) -> Result<(), Error> {
    use crate::repo::object_deletions::{self, DeletionReason, Due, NewDeletion};
    if !access.manage {
        return Err(Error::Forbidden);
    }
    let row = load(tx, access, id, true).await?.row;
    let candidate = repo::applications::candidate_of(tx, access.unit, row.application_id)
        .await?
        .ok_or(Error::NotFound)?;
    repo::candidates::get_for_update(tx, access.unit, candidate)
        .await?
        .ok_or(Error::NotFound)?;
    repo::applications::lock_for_interview(tx, access.unit, row.application_id)
        .await?
        .ok_or(Error::NotFound)?;
    let org = tx.organization_id().as_uuid();
    let unit = access.unit.as_uuid();
    let interview = id.as_uuid();
    sqlx::query(&tenant_sql(
        "SELECT id FROM interviews
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 FOR UPDATE",
    ))
    .bind(org)
    .bind(unit)
    .bind(interview)
    .fetch_optional(tx.conn())
    .await?
    .ok_or(Error::NotFound)?;
    let mut keys = remove_children(tx, unit, interview).await?;
    keys.push(
        sqlx::query_scalar(&tenant_sql(DELETE_INTERVIEW))
            .bind(org)
            .bind(unit)
            .bind(interview)
            .fetch_one(tx.conn())
            .await?,
    );
    for key in keys.into_iter().flatten() {
        let key = crate::storage::ObjectKey::parse_stored(&key)
            .map_err(|error| DbError::Query(Box::new(error)))?;
        object_deletions::schedule(
            tx,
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
    audit(
        tx,
        access,
        candidate,
        AuditEvent::InterviewDeleted { interview_id: id },
        now,
    )
    .await
}

/// Read under a single snapshot so the index and the JSON are from the same revision.
pub async fn read(
    tx: &mut TenantTx,
    access: Access,
    id: InterviewId,
    query: Option<&str>,
) -> Result<(Vec<Segment>, Vec<u32>), Error> {
    let authorized = load(tx, access, id, false).await?;
    read_content(tx, authorized, query).await
}

const TRANSCRIPT: &str = "
SELECT transcript_segments_json, to_jsonb(status) FROM interviews
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND status <> 'purged'";

async fn read_content(
    tx: &mut TenantTx,
    authorized: AuthorizedInterview,
    query: Option<&str>,
) -> Result<(Vec<Segment>, Vec<u32>), Error> {
    let AuthorizedInterview { access, id, .. } = authorized;
    let (segments, Json(status)): (Option<Json<Vec<Segment>>>, Json<InterviewStatus>) =
        sqlx::query_as(&tenant_sql(TRANSCRIPT))
            .bind(tx.organization_id().as_uuid())
            .bind(access.unit.as_uuid())
            .bind(id.as_uuid())
            .fetch_optional(tx.conn())
            .await?
            .ok_or(Error::NotFound)?;
    let segments = segments.ok_or(Error::NoTranscript(status))?.0;
    let Some(query) = query else {
        return Ok((segments, Vec::new()));
    };
    let matches: Vec<i32> = sqlx::query_scalar(&tenant_sql(MATCHES))
        .bind(tx.organization_id().as_uuid())
        .bind(access.unit.as_uuid())
        .bind(id.as_uuid())
        .bind(search::query(query)?)
        .fetch_all(tx.conn())
        .await?;
    Ok((segments, matches.into_iter().map(|id| id as u32).collect()))
}

pub(super) async fn index_segments(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: InterviewId,
    segments: &[Segment],
) -> Result<(), DbError> {
    let indexed: Vec<_> = segments
        .iter()
        .map(|segment| IndexedSegment {
            segment_id: segment.segment_id,
            speaker: segment.speaker,
            start_ms: segment.start_ms,
            end_ms: segment.end_ms,
            text: &segment.text,
            words: search::index_words(&segment.text),
        })
        .collect();
    sqlx::query(&tenant_sql(REPLACE_INDEX))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(Json(indexed))
        .execute(tx.conn())
        .await?;
    Ok(())
}
