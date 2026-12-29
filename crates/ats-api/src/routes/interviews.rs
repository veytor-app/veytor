//! Recorded interviews: transcripts, speaker roles, recordings and keyword search
//! (interviews spec §7.2 and §7.3; ADR 0026).

use ats_core::auth::permissions::UnitPermission;
use axum::extract::Path;
use axum::http::StatusCode;

use crate::auth::BusinessUnitScope;
use crate::error::{ApiError, ProblemDetails};
use crate::interview_contract::{
    CopilotInterviewUpload, Interview, InterviewList, RecordingBytes, SpeakersInput, Transcript,
};
use crate::routes::team::path_id;

/// What every operation checks first: a person's session, never an API key, with `permission`
/// in the unit.
fn reach(scope: &BusinessUnitScope, permission: UnitPermission) -> Result<(), ApiError> {
    scope.ctx.staff_principal().ok_or(ApiError::Forbidden)?;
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
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    reach(&scope, UnitPermission::InterviewsFeedbackWrite)?;
    path_id(&raw)?;
    // Nothing is stored under this ID yet.
    Err(ApiError::NotFound)
}

/// The recorded interviews of an application, newest first.
///
/// Requires `interviews.read`; a panelist sees their own.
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
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    reach(&scope, UnitPermission::InterviewsFeedbackWrite)?;
    path_id(&raw)?;
    // Nothing is stored under this ID yet.
    Err(ApiError::NotFound)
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
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    reach(&scope, UnitPermission::InterviewsFeedbackWrite)?;
    path_id(&raw)?;
    // Nothing is stored under this ID yet.
    Err(ApiError::NotFound)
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
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    reach(&scope, UnitPermission::InterviewsManage)?;
    path_id(&raw)?;
    // Nothing is stored under this ID yet.
    Err(ApiError::NotFound)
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
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    reach(&scope, UnitPermission::InterviewsFeedbackWrite)?;
    path_id(&raw)?;
    // Nothing is stored under this ID yet.
    Err(ApiError::NotFound)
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
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    reach(&scope, UnitPermission::InterviewsFeedbackWrite)?;
    path_id(&raw)?;
    // Nothing is stored under this ID yet.
    Err(ApiError::NotFound)
}

/// Attach the recording: an MP4 or WebM file, sent as the body.
///
/// Requires `interviews.manage`, or a panel row for this application and stage.
#[utoipa::path(
    put, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording", tag = "recorded-interviews",
    operation_id = "putInterviewRecording",
    params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid")),
    request_body(content = RecordingBytes, content_type = "application/octet-stream"),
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
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    reach(&scope, UnitPermission::InterviewsFeedbackWrite)?;
    path_id(&raw)?;
    // Nothing is stored under this ID yet.
    Err(ApiError::NotFound)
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
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    reach(&scope, UnitPermission::InterviewsManage)?;
    path_id(&raw)?;
    // Nothing is stored under this ID yet.
    Err(ApiError::NotFound)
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
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    reach(&scope, UnitPermission::InterviewsFeedbackWrite)?;
    path_id(&raw)?;
    // Nothing is stored under this ID yet.
    Err(ApiError::NotFound)
}
