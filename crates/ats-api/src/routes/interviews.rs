//! Recorded interviews: transcripts, speaker roles, recordings and keyword search
//! (interviews spec §7.2 and §7.3; ADR 0026).

pub(crate) mod media;
pub mod room;
pub(crate) mod synthesis;

use crate::app::AppState;
use crate::error::{ApiJson, FieldError};
use crate::routes::team::{database_error, end_guarded};
use ats_core::auth::permissions::UnitPermission;
use ats_core::ids::{ApplicationId, InterviewId, PipelineStageId, UserId};
use ats_core::interviews::recording;
use ats_core::interviews::{
    transcripts::{self, Access},
    webvtt,
};
use ats_core::privacy::guard::ConsentError;
use ats_core::repo;
use axum::Json;
use axum::extract::{Path, Query, Request, State, rejection::QueryRejection};
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::Response;

use crate::auth::{BusinessUnitScope, scope::StaffBusinessUnitScope};
use crate::error::{ApiError, ProblemDetails};
use crate::interview_contract::{
    CopilotInterviewUpload, Interview, InterviewAttempts, InterviewList, InterviewSummary,
    Interviewer, Recording, RecordingBytes, SpeakerLabel, SpeakersInput, Transcript,
};
use crate::routes::candidates::{consent_summaries, summary_of};
use crate::routes::team::path_id;

pub(crate) const MAX_UPLOAD_BODY_BYTES: usize = webvtt::MAX_BYTES + 64 * 1024;

fn access(scope: &BusinessUnitScope) -> Result<Access, ApiError> {
    reach(scope, UnitPermission::InterviewsFeedbackWrite)?;
    let unit = scope.business_unit.id;
    Ok(Access {
        unit,
        user: scope.ctx.user_id().ok_or(ApiError::Forbidden)?,
        read: scope
            .ctx
            .require_in(unit, UnitPermission::InterviewsRead)
            .is_ok(),
        manage: scope
            .ctx
            .require_in(unit, UnitPermission::InterviewsManage)
            .is_ok(),
    })
}

fn invalid(pointer: &str, code: impl ToString) -> ApiError {
    ApiError::Validation(vec![FieldError::with_code(
        pointer,
        code.to_string(),
        "Check the submitted value.",
    )])
}

fn interview_error(error: transcripts::Error, state: &AppState) -> ApiError {
    match error {
        transcripts::Error::NotFound | transcripts::Error::Consent(ConsentError::NotFound) => {
            ApiError::NotFound
        }
        transcripts::Error::Forbidden => ApiError::Forbidden,
        transcripts::Error::SynthesisUnavailable(detail) => ApiError::SynthesisUnavailable(detail),
        transcripts::Error::State => ApiError::InterviewStateConflict { status: None },
        transcripts::Error::NoTranscript(status) => ApiError::InterviewStateConflict {
            status: Some(status),
        },
        transcripts::Error::Speakers(error) => invalid("/roles", error),
        transcripts::Error::Search(error) => invalid("/q", error),
        transcripts::Error::Consent(ConsentError::CandidateAnonymized) => {
            ApiError::CandidateAnonymized
        }
        transcripts::Error::Consent(ConsentError::NoActiveConsent { purpose }) => {
            ApiError::ConsentRequired { purpose }
        }
        transcripts::Error::Consent(ConsentError::Database(error))
        | transcripts::Error::Database(error) => database_error(error, state.lock_timeout),
        transcripts::Error::Consent(error) => ApiError::internal(error),
    }
}

struct Parts {
    stage: PipelineStageId,
    interviewer: UserId,
    cues: Vec<webvtt::Cue>,
}

async fn parse_upload(mut multipart: axum::extract::Multipart) -> Result<Parts, ApiError> {
    let failed = |error: axum::extract::multipart::MultipartError| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::PayloadTooLarge
        } else {
            ApiError::MalformedRequest
        }
    };
    let parts = || invalid("", "multipart.parts");
    let mut stage = None;
    let mut interviewer = None;
    let mut cues = None;
    while let Some(field) = multipart.next_field().await.map_err(failed)? {
        match field.name() {
            Some("stage_id") if stage.is_none() => {
                let id = field
                    .text()
                    .await
                    .map_err(failed)?
                    .parse()
                    .map_err(|_| invalid("/stage_id", "invalid_uuid"))?;
                stage = Some(PipelineStageId::from_uuid(id));
            }
            Some("interviewer_user_id") if interviewer.is_none() => {
                let id = field
                    .text()
                    .await
                    .map_err(failed)?
                    .parse()
                    .map_err(|_| invalid("/interviewer_user_id", "invalid_uuid"))?;
                interviewer = Some(UserId::from_uuid(id));
            }
            Some("transcript") if cues.is_none() => {
                if field.content_type() != Some("text/vtt") {
                    return Err(ApiError::UnsupportedMediaType);
                }
                let bytes = field.bytes().await.map_err(failed)?;
                cues = Some(webvtt::parse(&bytes).map_err(|error| invalid("/transcript", error))?);
            }
            _ => return Err(parts()),
        }
    }
    Ok(Parts {
        stage: stage.ok_or_else(parts)?,
        interviewer: interviewer.ok_or_else(parts)?,
        cues: cues.ok_or_else(parts)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{FromRequest, Multipart, Request};

    #[tokio::test]
    async fn multipart_transcripts_validate_parts_and_preserve_the_speaker_label() {
        let stage = uuid::Uuid::new_v4();
        let interviewer = uuid::Uuid::new_v4();
        let fields = format!(
            "--b\r\nContent-Disposition: form-data; name=\"stage_id\"\r\n\r\n{stage}\r\n\
             --b\r\nContent-Disposition: form-data; name=\"interviewer_user_id\"\r\n\r\n{interviewer}\r\n"
        );
        let file = "--b\r\nContent-Disposition: form-data; name=\"transcript\"; filename=\"meeting.vtt\"\r\n\
                    Content-Type: text/vtt\r\n\r\nWEBVTT\n\n00:00.000 --> 00:01.000\nAlex: Hello\r\n";
        for (body, valid) in [
            (format!("{fields}{file}--b--\r\n"), true),
            (format!("{fields}{file}{file}--b--\r\n"), false),
            (format!("{fields}--b--\r\n"), false),
        ] {
            let request = Request::builder()
                .header("content-type", "multipart/form-data; boundary=b")
                .body(axum::body::Body::from(body))
                .unwrap();
            let multipart = Multipart::from_request(request, &()).await.unwrap();
            let result = parse_upload(multipart).await;
            if valid {
                let parts = result.unwrap();
                assert_eq!(parts.stage.as_uuid(), stage);
                assert_eq!(parts.interviewer.as_uuid(), interviewer);
                assert_eq!(parts.cues[0].label.as_deref(), Some("Alex"));
            } else {
                assert!(matches!(result, Err(ApiError::Validation(_))));
            }
        }
    }
}

/// What every operation checks first: a person's session, never an API key, with `permission`
/// in the unit.
fn reach(scope: &BusinessUnitScope, permission: UnitPermission) -> Result<(), ApiError> {
    scope.ctx.require_in(scope.business_unit.id, permission)?;
    Ok(())
}

/// Upload the WebVTT transcript of a human interview.
///
/// Requires `interviews.manage`, or a panel row for this application and stage.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews/copilot", tag = "recorded-interviews",
    operation_id = "createCopilotInterview",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    request_body(content = CopilotInterviewUpload, content_type = "multipart/form-data"),
    responses(
        (status = 201, description = "Waiting for the speaker roles.", body = Interview),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Consent Required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate Anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload Too Large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 415, description = "Unsupported Media Type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable, or a lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_copilot_interview(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    request: Request,
) -> Result<(StatusCode, Json<Interview>), ApiError> {
    use axum::extract::FromRequest;
    let access = access(&scope)?;
    let application = ApplicationId::from_uuid(path_id(&raw)?);
    let mut lookup = scope.ctx.tenant_read_snapshot().await?;
    transcripts::require_application(&mut lookup, access, application)
        .await
        .map_err(|error| interview_error(error, &state))?;
    lookup.commit().await?;
    let multipart = axum::extract::Multipart::from_request(request, &state)
        .await
        .map_err(|_| ApiError::UnsupportedMediaType)?;
    let parts = tokio::time::timeout(std::time::Duration::from_secs(30), parse_upload(multipart))
        .await
        .map_err(|_| ApiError::service_unavailable("The transcript upload took too long."))??;
    let upload = transcripts::Upload {
        application,
        stage: parts.stage,
        interviewer: parts.interviewer,
        cues: parts.cues,
    };
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let result = async {
        let id = transcripts::create(&mut tx, access, &upload, &|| state.clock.now()).await?;
        transcripts::get(&mut tx, access, id).await
    }
    .await
    .map_err(|error| interview_error(error, &state));
    let row = end_guarded(tx, result, state.lock_timeout).await?;
    Ok((StatusCode::CREATED, Json(detail(row))))
}

fn interviewer(row: &transcripts::Metadata) -> Option<Interviewer> {
    row.interviewer_user_id
        .zip(row.interviewer_name.as_ref())
        .map(|(id, name)| Interviewer {
            id,
            name: name.clone(),
        })
}

fn detail(row: transcripts::Metadata) -> Interview {
    let interviewer = interviewer(&row);
    let attempts = (row.kind.0 == ats_core::interviews::InterviewKind::AiAutonomousVoice)
        .then_some(InterviewAttempts {
            practice_used: row.practice_attempts_used as u16,
            official_used: row.official_attempts_used as u16,
            max_practice: row.max_practice_attempts as u16,
            max_official: row.max_official_attempts as u16,
        });
    Interview {
        id: row.id,
        application_id: row.application_id,
        stage_id: row.stage_id,
        kind: row.kind.0,
        status: row.status.0,
        locale: row.locale,
        interviewer,
        speaker_labels: row
            .speaker_labels
            .0
            .into_iter()
            .map(|label| SpeakerLabel {
                label: label.label,
                role: label.role,
            })
            .collect(),
        duration_ms: row.duration_ms.map(|ms| ms as u32),
        has_transcript: row.has_transcript,
        recording: row
            .recording_content_kind
            .zip(row.recording_size_bytes)
            .map(|(content_type, size)| Recording {
                content_type,
                size_bytes: size as u64,
            }),
        attempts,
        expires_at: row.expires_at,
        opted_out_at: row.opted_out_at,
        created_at: row.created_at,
        completed_at: row.completed_at,
        synthesis: row.synthesis.map(|value| value.0),
    }
}

/// The recorded interviews of an application, newest first.
///
/// Requires `interviews.read`; a panelist of the application sees their own.
///
/// Also says the state of the candidate's recording consent.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews", tag = "recorded-interviews",
    operation_id = "listRecordedInterviews",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Newest first.", body = InterviewList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_recorded_interviews(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<InterviewList>, ApiError> {
    let access = access(&scope)?;
    let application = ApplicationId::from_uuid(path_id(&raw)?);
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let rows = transcripts::list(&mut tx, access, application)
        .await
        .map_err(|error| interview_error(error, &state))?;
    let candidate = transcripts::application_candidate(&mut tx, access, application)
        .await
        .map_err(|error| interview_error(error, &state))?;
    let found = repo::candidates::get_many(&mut tx, access.unit, &[candidate.as_uuid()]).await?;
    if found.is_empty() {
        return Err(ApiError::NotFound);
    }
    let consents = consent_summaries(&mut tx, &scope, &found, state.clock.now()).await?;
    tx.commit().await?;
    let consent = summary_of(&consents, candidate).interview_recording.status;
    let items = rows
        .into_iter()
        .map(|row| InterviewSummary {
            id: row.id,
            application_id: row.application_id,
            stage_id: row.stage_id,
            kind: row.kind.0,
            status: row.status.0,
            interviewer: interviewer(&row),
            duration_ms: row.duration_ms.map(|ms| ms as u32),
            has_transcript: row.has_transcript,
            has_recording: row.recording_size_bytes.is_some(),
            created_at: row.created_at,
            completed_at: row.completed_at,
        })
        .collect();
    Ok(Json(InterviewList { items, consent }))
}

/// One recorded interview.
///
/// Requires `interviews.read`, or being the interviewer and still on the panel.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}", tag = "recorded-interviews",
    operation_id = "getRecordedInterview",
    params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The interview.", body = Interview),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_recorded_interview(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<Json<Interview>, ApiError> {
    let access = access(&scope)?;
    let id = InterviewId::from_uuid(path_id(&raw)?);
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let row = transcripts::get(&mut tx, access, id)
        .await
        .map_err(|error| interview_error(error, &state))?;
    tx.commit().await?;
    Ok(Json(detail(row)))
}

/// Delete an interview with its transcript and recording.
///
/// Requires `interviews.manage`.
#[utoipa::path(
    delete, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}", tag = "recorded-interviews",
    operation_id = "deleteRecordedInterview",
    params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid")),
    responses(
        (status = 204, description = "Deleted."),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable, or a lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn delete_recorded_interview(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    reach(&scope, UnitPermission::InterviewsManage)?;
    let access = access(&scope)?;
    let id = InterviewId::from_uuid(path_id(&raw)?);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let result = transcripts::delete(&mut tx, access, id, state.clock.now())
        .await
        .map_err(|error| interview_error(error, &state));
    end_guarded(tx, result, state.lock_timeout).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Set the role of every speaker label.
///
/// Requires `interviews.manage`, or a panel row for this application and stage.
#[utoipa::path(
    put, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/speakers", tag = "recorded-interviews",
    operation_id = "setInterviewSpeakers",
    params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid")),
    request_body = SpeakersInput,
    responses(
        (status = 200, description = "Ready.", body = Interview),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Interview State Conflict, or Consent Required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate Anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable, or a lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn set_interview_speakers(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    input: Result<ApiJson<SpeakersInput>, ApiError>,
) -> Result<Json<Interview>, ApiError> {
    let access = access(&scope)?;
    let id = InterviewId::from_uuid(path_id(&raw)?);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let result = async {
        let ApiJson(input) = match input {
            Ok(input) => input,
            Err(error) => {
                transcripts::require_speaker_write(&mut tx, access, id)
                    .await
                    .map_err(|error| interview_error(error, &state))?;
                return Err(error);
            }
        };
        let roles: Vec<_> = input
            .roles
            .iter()
            .map(|role| (role.label.as_str(), role.role))
            .collect();
        transcripts::set_roles(&mut tx, access, id, &roles, &|| state.clock.now())
            .await
            .map_err(|error| interview_error(error, &state))?;
        transcripts::get(&mut tx, access, id)
            .await
            .map_err(|error| interview_error(error, &state))
    }
    .await;
    let row = end_guarded(tx, result, state.lock_timeout).await?;
    Ok(Json(detail(row)))
}

/// The transcript, and the segments that match a keyword search.
///
/// Requires `interviews.read`, or being the interviewer and still on the panel.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/transcript", tag = "recorded-interviews",
    operation_id = "getInterviewTranscript",
    params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid"), ("q" = Option<String>, Query, max_length = 200, description = "1 to 10 words; a segment matches when it has all of them.")),
    responses(
        (status = 200, description = "The transcript.", body = Transcript),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Interview State Conflict: no transcript yet.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_interview_transcript(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    query: Result<Query<TranscriptQuery>, QueryRejection>,
) -> Result<Json<Transcript>, ApiError> {
    let access = access(&scope)?;
    let id = InterviewId::from_uuid(path_id(&raw)?);
    let Query(query) = query.map_err(|_| ApiError::MalformedRequest)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let (segments, matches) = transcripts::read(&mut tx, access, id, query.q.as_deref())
        .await
        .map_err(|error| interview_error(error, &state))?;
    tx.commit().await?;
    Ok(Json(Transcript { segments, matches }))
}

#[derive(serde::Deserialize)]
pub struct TranscriptQuery {
    q: Option<String>,
}

/// Attach the recording: an MP4 or WebM file, sent as the body.
///
/// Requires `interviews.manage`, or a panel row for this application and stage.
#[utoipa::path(
    put, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording", tag = "recorded-interviews",
    operation_id = "putInterviewRecording",
    params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid")),
    request_body(content(
        (RecordingBytes = "video/mp4"),
        (RecordingBytes = "video/webm"),
        (RecordingBytes = "audio/webm"),
    )),
    responses(
        (status = 200, description = "The interview.", body = Interview),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Interview State Conflict, or Consent Required.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate Anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload Too Large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 415, description = "Unsupported Media Type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable, or a lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn put_interview_recording(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    request: Request,
) -> Result<Json<Interview>, ApiError> {
    let access = access(&scope)?;
    let id = InterviewId::from_uuid(path_id(&raw)?);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let result = recording::reserve(&mut tx, access, id, &|| state.clock.now())
        .await
        .map_err(|error| interview_error(error, &state))
        .and_then(|pending| Ok((pending, media::prepare_upload(&state, request)?)));
    let (pending, prepared) = end_guarded(tx, result, state.lock_timeout).await?;
    let upload = media::upload(&pending, prepared).await;
    let now = state.clock.now();
    if now >= pending.first_cleanup() {
        let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
        let result = recording::reconcile_late_upload(&mut tx, &pending, now)
            .await
            .map_err(|error| interview_error(error, &state));
        end_guarded(tx, result, state.lock_timeout).await?;
        return Err(ApiError::service_unavailable("Recording upload expired"));
    }
    let file = upload?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let result = async {
        recording::attach(&mut tx, access, &pending, &file, &|| state.clock.now()).await?;
        transcripts::get(&mut tx, access, id).await
    }
    .await
    .map_err(|error| interview_error(error, &state));
    let row = end_guarded(tx, result, state.lock_timeout).await?;
    Ok(Json(detail(row)))
}

/// Delete the recording.
///
/// Requires `interviews.manage`.
#[utoipa::path(
    delete, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording", tag = "recorded-interviews",
    operation_id = "deleteInterviewRecording",
    params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid")),
    responses(
        (status = 204, description = "Deleted."),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable, or a lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn delete_interview_recording(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    reach(&scope, UnitPermission::InterviewsManage)?;
    let access = access(&scope)?;
    let id = InterviewId::from_uuid(path_id(&raw)?);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let result = ats_core::interviews::recording::delete(&mut tx, access, id, state.clock.now())
        .await
        .map_err(|error| interview_error(error, &state));
    end_guarded(tx, result, state.lock_timeout).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Play the recording. A single `Range` is answered with at most 8 MiB.
///
/// Requires `interviews.read`, or being the interviewer and still on the panel.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording", tag = "recorded-interviews",
    operation_id = "getInterviewRecording",
    params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid"), ("Range" = Option<String>, Header, description = "One byte range.")),
    responses(
        (status = 200, description = "The whole file.", body = RecordingBytes, content_type = "application/octet-stream"),
        (status = 206, description = "The requested range.", body = RecordingBytes, content_type = "application/octet-stream"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 416, description = "Range Not Satisfiable.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable, or a lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_interview_recording(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let access = access(&scope)?;
    let id = InterviewId::from_uuid(path_id(&raw)?);
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let file = recording::for_staff(&mut tx, access, id, &|| state.clock.now())
        .await
        .map_err(|error| interview_error(error, &state))?;
    tx.commit().await?;
    media::play(&state, scope.ctx.organization_id, file, &headers).await
}

/// Play a candidate's recording from a completed portal export.
#[utoipa::path(
    get, path = "/v1/export-files/interview-recording/{token}", tag = "files",
    operation_id = "downloadExportInterviewRecording",
    params(("token" = String, Path, description = "The recording link from the portal export."),
        ("Range" = Option<String>, Header, description = "One byte range.")),
    responses(
        (status = 200, description = "The whole recording.", body = RecordingBytes, content_type = "application/octet-stream"),
        (status = 206, description = "Up to 8 MiB of the recording.", body = RecordingBytes, content_type = "application/octet-stream"),
        (status = 404, description = "The link is invalid, expired or no longer available.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 416, description = "Range Not Satisfiable.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Playback unavailable. Retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn download_export_interview_recording(
    State(state): State<AppState>,
    token: Result<Path<String>, axum::extract::rejection::PathRejection>,
    headers: HeaderMap,
) -> Response {
    use axum::response::IntoResponse;
    let result = async {
        let Path(token) = token.map_err(|_| ApiError::NotFound)?;
        let (org, file) = ats_core::interviews::export_link::resolve(
            &state.pool,
            &state.digest_keys,
            &token,
            &|| state.clock.now(),
        )
        .await
        .map_err(|error| interview_error(error, &state))?;
        media::play(&state, org, file, &headers).await
    }
    .await;
    let mut response = result.into_response();
    response
        .extensions_mut()
        .insert(crate::error::FixedInstance(
            "/v1/export-files/interview-recording/{token}",
        ));
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        "no-store".parse().unwrap(),
    );
    response.headers_mut().insert(
        axum::http::header::REFERRER_POLICY,
        "no-referrer".parse().unwrap(),
    );
    response
}
