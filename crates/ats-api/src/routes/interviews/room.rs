//! Staff invitations and the public candidate room (interviews §7.5–7.6).
use super::{detail, invalid, reach};
use crate::{
    app::AppState,
    auth::{ClientIp, scope::StaffBusinessUnitScope},
    error::{ApiError, ApiJson, ProblemDetails},
    interview_contract::{Interview, InvitationConflict},
    routes::team::path_id,
};
use ats_core::{
    ai::Clock,
    auth::permissions::UnitPermission,
    country_packs::Purpose,
    extensions::interviewer::*,
    ids::{ApplicationId, InterviewAttemptId, InterviewId},
    interviews::room::{self, RoomLink},
    storage::{BackendFailure, StorageError},
};
use axum::{
    Json,
    extract::{FromRequestParts, Multipart, Path, Request, State, multipart::MultipartRejection},
    http::{StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use std::sync::Arc;

const CLIP_MAX_BYTES: usize = 8 * 1024 * 1024;
const RECORDING_MAX_BYTES: u64 = 64 * 1024 * 1024;

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::Disabled => Self::EnterpriseFeature,
            Error::InvalidToken => Self::InvalidInterviewLink,
            Error::NotFound => Self::NotFound,
            Error::AlreadyOpen(id) => Self::InterviewAlreadyOpen {
                interview_id: id.as_uuid(),
            },
            Error::Anonymized => Self::CandidateAnonymized,
            Error::NoEmail => invalid("/candidate", "candidate.no_email"),
            Error::NoticeChanged => Self::NoticeChanged,
            Error::ConsentRequired => Self::ConsentRequired {
                purpose: Purpose::InterviewRecording,
            },
            Error::StateConflict => Self::InterviewStateConflict { status: None },
            Error::AttemptsExhausted { mode, limit } => Self::AttemptsExhausted { mode, limit },
            Error::AttemptInProgress(id) => Self::AttemptInProgress {
                attempt_id: id.as_uuid(),
            },
            Error::TimeOver => Self::AttemptTimeOver,
            Error::TurnClaimed(retry_after) => Self::InterviewTurnClaimed { retry_after },
            Error::RetryableUnavailable(retry_after) => {
                Self::InterviewTurnUnavailable { retry_after }
            }
            Error::RateLimited(retry_after) => Self::RateLimited { retry_after },
            Error::TooLarge => Self::PayloadTooLarge,
            Error::UnsupportedMedia => Self::UnsupportedMediaType,
            Error::InvalidMedia(code) => invalid("/audio", code),
            Error::Unavailable => Self::service_unavailable("Interview service unavailable"),
        }
    }
}

/// Refuses a disabled feature, a bad link and a spent rate limit before the candidate's
/// request body is read.
pub struct RoomAccess {
    service: Arc<dyn AiInterviewer>,
    link: RoomLink,
}

impl FromRequestParts<AppState> for RoomAccess {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let service = state.extensions.interviewer.clone();
        if !service.available() {
            return Err(ApiError::EnterpriseFeature);
        }
        let Ok(ClientIp(ip)) = ClientIp::from_request_parts(parts, state).await;
        let mut values = parts.headers.get_all(header::AUTHORIZATION).iter();
        let token = values
            .next()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Interview "))
            .filter(|token| !token.is_empty() && !token.contains(char::is_whitespace))
            .ok_or(ApiError::InvalidInterviewLink)?;
        if values.next().is_some() {
            return Err(ApiError::InvalidInterviewLink);
        }
        let key = state
            .interview_link_key
            .as_ref()
            .ok_or(ApiError::InvalidInterviewLink)?;
        let link = room::admit(&state.pool, key, token, ip, state.clock.now()).await?;
        Ok(Self { service, link })
    }
}

impl RoomAccess {
    async fn call(
        self,
        operation: RoomOperation,
        status: StatusCode,
    ) -> Result<Response, ApiError> {
        let result = self.service.room(self.link, operation).await?;
        Ok(match result {
            RoomResult::Open(room) => Json(room).into_response(),
            RoomResult::Granted => status.into_response(),
            RoomResult::OptedOut(value) => Json(value).into_response(),
            RoomResult::Attempt(attempt) => (status, Json(attempt)).into_response(),
            RoomResult::Answer(answer) => Json(answer).into_response(),
            RoomResult::Recorded => StatusCode::NO_CONTENT.into_response(),
        })
    }
}

#[derive(utoipa::ToSchema)]
pub struct AnswerForm {
    #[schema(format = "uuid")]
    pub client_turn_id: String,
    #[schema(format = "uuid")]
    pub question_id: String,
    pub start_ms: u32,
    pub end_ms: u32,
    #[schema(value_type=String, format=Binary, content_media_type="audio/webm")]
    pub audio: Vec<u8>,
}

#[derive(utoipa::ToSchema)]
#[schema(value_type=String, format=Binary)]
pub struct RoomRecording(pub Vec<u8>);

async fn clip(mut form: Multipart, clock: &dyn Clock) -> Result<AnswerClip, ApiError> {
    let bad = || invalid("", "multipart.parts");
    let mut client = None;
    let mut question = None;
    let mut start = None;
    let mut end = None;
    let mut audio = None;
    while let Some(field) = form.next_field().await.map_err(multipart_error)? {
        match field.name() {
            Some("client_turn_id") if client.is_none() => {
                client = field.text().await.map_err(multipart_error)?.parse().ok()
            }
            Some("question_id") if question.is_none() => {
                question = field.text().await.map_err(multipart_error)?.parse().ok()
            }
            Some("start_ms") if start.is_none() => {
                start = field.text().await.map_err(multipart_error)?.parse().ok()
            }
            Some("end_ms") if end.is_none() => {
                end = field.text().await.map_err(multipart_error)?.parse().ok()
            }
            Some("audio") if audio.is_none() => {
                let content_type = field
                    .content_type()
                    .ok_or(ApiError::UnsupportedMediaType)?
                    .to_owned();
                let bytes = field.bytes().await.map_err(multipart_error)?;
                if bytes.len() > CLIP_MAX_BYTES {
                    return Err(ApiError::PayloadTooLarge);
                }
                audio = Some(Upload {
                    content_type,
                    bytes: bytes.to_vec(),
                });
            }
            _ => return Err(bad()),
        }
    }
    Ok(AnswerClip {
        received_at: clock.now(),
        client_turn_id: client.ok_or_else(bad)?,
        question_id: question.ok_or_else(bad)?,
        start_ms: start.ok_or_else(bad)?,
        end_ms: end.ok_or_else(bad)?,
        audio: audio.ok_or_else(bad)?,
    })
}

fn multipart_error(error: axum::extract::multipart::MultipartError) -> ApiError {
    if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::PayloadTooLarge
    } else {
        ApiError::MalformedRequest
    }
}

#[utoipa::path(post, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/recorded-interviews/ai", tag = "recorded-interviews", operation_id = "inviteAiInterview",
params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
request_body(content = Invitation, content_type = "application/json"),
extensions(("x-enterprise-module" = json!("base"))),
responses(
(status = 201, description = "Invite.", body = Interview, ),
(status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 403, description = "enterprise-feature, forbidden or csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 409, description = "interview-already-open includes interview_id. interview-state-conflict has no interview_id.", body = InvitationConflict, content_type = "application/problem+json"),
(status = 410, description = "candidate-anonymized", body = ProblemDetails, content_type = "application/problem+json"),
(status = 422, description = "candidate.no_email or invalid invitation.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 503, description = "Interview service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 400, description = "malformed-request", body = ProblemDetails, content_type = "application/problem+json"),
))]
pub async fn invite(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, id)): Path<(String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    reach(&scope, UnitPermission::InterviewsManage)?;
    let service = &state.extensions.interviewer;
    if !service.available() {
        return Err(ApiError::EnterpriseFeature);
    }
    let principal = scope.ctx.staff_principal().ok_or(ApiError::Forbidden)?;
    let ApiJson(input) =
        <ApiJson<Invitation> as axum::extract::FromRequest<AppState>>::from_request(
            request, &state,
        )
        .await?;
    if !(3..=8).contains(&input.question_count) {
        return Err(invalid("/question_count", "interview.question_count"));
    }
    if !(1..=14).contains(&input.expires_in_days) {
        return Err(invalid("/expires_in_days", "interview.expires_in_days"));
    }
    if input
        .locale
        .as_deref()
        .is_some_and(|locale| !matches!(locale, "en-US" | "pt-BR"))
    {
        return Err(invalid("/locale", "interview.locale"));
    }
    let operation = StaffOperation::Invite(ApplicationId::from_uuid(path_id(&id)?), input);
    let result = service
        .staff(principal, scope.business_unit.id, operation)
        .await?;
    match result {
        StaffResult::Interview(row) => {
            Ok((StatusCode::CREATED, Json(detail(*row))).into_response())
        }
        _ => Err(ApiError::internal("Unexpected staff interview response")),
    }
}

#[utoipa::path(post, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/resend", tag = "recorded-interviews", operation_id = "resendAiInterview",
params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid")),
extensions(("x-enterprise-module" = json!("base"))),
responses(
(status = 200, description = "Resend. The status stays and link_version goes up by 1, so earlier links stop working.", body = Interview, ),
(status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 403, description = "enterprise-feature, forbidden or csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 409, description = "interview-state-conflict, also when no official attempt is left.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 503, description = "Interview service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
))]
pub async fn resend(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    reach(&scope, UnitPermission::InterviewsManage)?;
    let service = &state.extensions.interviewer;
    if !service.available() {
        return Err(ApiError::EnterpriseFeature);
    }
    let principal = scope.ctx.staff_principal().ok_or(ApiError::Forbidden)?;
    let operation = StaffOperation::Resend(InterviewId::from_uuid(path_id(&id)?));
    let result = service
        .staff(principal, scope.business_unit.id, operation)
        .await?;
    match result {
        StaffResult::Interview(row) => Ok((StatusCode::OK, Json(detail(*row))).into_response()),
        _ => Err(ApiError::internal("Unexpected staff interview response")),
    }
}

#[utoipa::path(post, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/cancel", tag = "recorded-interviews", operation_id = "cancelAiInterview",
params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid")),
extensions(("x-enterprise-module" = json!("base"))),
responses(
(status = 200, description = "Cancel.", body = Interview, ),
(status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 403, description = "enterprise-feature, forbidden or csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 409, description = "interview-state-conflict", body = ProblemDetails, content_type = "application/problem+json"),
(status = 503, description = "Interview service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
))]
pub async fn cancel(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    reach(&scope, UnitPermission::InterviewsManage)?;
    let service = &state.extensions.interviewer;
    if !service.available() {
        return Err(ApiError::EnterpriseFeature);
    }
    let principal = scope.ctx.staff_principal().ok_or(ApiError::Forbidden)?;
    let operation = StaffOperation::Cancel(InterviewId::from_uuid(path_id(&id)?));
    let result = service
        .staff(principal, scope.business_unit.id, operation)
        .await?;
    match result {
        StaffResult::Interview(row) => Ok((StatusCode::OK, Json(detail(*row))).into_response()),
        _ => Err(ApiError::internal("Unexpected staff interview response")),
    }
}

#[utoipa::path(get, path = "/v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/attempts", tag = "recorded-interviews", operation_id = "listInterviewAttempts",
params(("business_unit_id" = String, Path, format = "uuid"), ("interview_id" = String, Path, format = "uuid")),
extensions(("x-enterprise-module" = json!("base"))),
responses(
(status = 200, description = "Attempts.", body = AttemptHistory, ),
(status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 403, description = "enterprise-feature, forbidden or csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 503, description = "Interview service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
))]
pub async fn attempts(
    State(state): State<AppState>,
    StaffBusinessUnitScope(scope): StaffBusinessUnitScope,
    Path((_, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    reach(&scope, UnitPermission::InterviewsRead)?;
    let service = &state.extensions.interviewer;
    if !service.available() {
        return Err(ApiError::EnterpriseFeature);
    }
    let principal = scope.ctx.staff_principal().ok_or(ApiError::Forbidden)?;
    let operation = StaffOperation::Attempts(InterviewId::from_uuid(path_id(&id)?));
    let result = service
        .staff(principal, scope.business_unit.id, operation)
        .await?;
    match result {
        StaffResult::Attempts(items) => Ok(Json(items).into_response()),
        _ => Err(ApiError::internal("Unexpected staff interview response")),
    }
}

#[utoipa::path(get, path = "/v1/interview-room", tag = "interview-room", operation_id = "getInterviewRoom",
security(("interviewLink" = [])),
extensions(("x-enterprise-module" = json!("base"))),
responses(
(status = 200, description = "Open.", body = InterviewRoom, ),
(status = 401, description = "invalid-token", body = ProblemDetails, content_type = "application/problem+json"),
(status = 403, description = "enterprise-feature or csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 429, description = "rate-limited", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the client may retry."))),
(status = 503, description = "Interview service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
))]
pub async fn open(access: RoomAccess) -> Result<Response, ApiError> {
    access.call(RoomOperation::Open, StatusCode::OK).await
}

#[utoipa::path(post, path = "/v1/interview-room/consent", tag = "interview-room", operation_id = "grantInterviewRoomConsent",
security(("interviewLink" = [])),
request_body(content = ConsentInput, content_type = "application/json"),
extensions(("x-enterprise-module" = json!("base"))),
responses(
(status = 200, description = "Consent.", ),
(status = 401, description = "invalid-token", body = ProblemDetails, content_type = "application/problem+json"),
(status = 403, description = "enterprise-feature or csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 429, description = "rate-limited", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the client may retry."))),
(status = 409, description = "notice-changed or interview-state-conflict", body = ProblemDetails, content_type = "application/problem+json"),
(status = 422, description = "Invalid input.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 400, description = "malformed-request", body = ProblemDetails, content_type = "application/problem+json"),
(status = 503, description = "Interview service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
))]
pub async fn consent(
    access: RoomAccess,
    ApiJson(input): ApiJson<ConsentInput>,
) -> Result<Response, ApiError> {
    access
        .call(RoomOperation::Consent(input), StatusCode::OK)
        .await
}

#[utoipa::path(post, path = "/v1/interview-room/opt-out", tag = "interview-room", operation_id = "optOutOfInterview",
security(("interviewLink" = [])),
extensions(("x-enterprise-module" = json!("base"))),
responses(
(status = 200, description = "Opt out. link_version goes up by 1, as it does when an invitation expires, so the link stops working.", body = OptOut, ),
(status = 401, description = "invalid-token", body = ProblemDetails, content_type = "application/problem+json"),
(status = 403, description = "enterprise-feature or csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 429, description = "rate-limited", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the client may retry."))),
(status = 409, description = "interview-state-conflict", body = ProblemDetails, content_type = "application/problem+json"),
(status = 503, description = "Interview service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
))]
pub async fn opt_out(access: RoomAccess) -> Result<Response, ApiError> {
    access.call(RoomOperation::OptOut, StatusCode::OK).await
}

#[utoipa::path(post, path = "/v1/interview-room/attempts", tag = "interview-room", operation_id = "startInterviewAttempt",
security(("interviewLink" = [])),
request_body(content = StartAttempt, content_type = "application/json"),
extensions(("x-enterprise-module" = json!("base"))),
responses(
(status = 201, description = "Start.", body = Attempt, ),
(status = 401, description = "invalid-token", body = ProblemDetails, content_type = "application/problem+json"),
(status = 403, description = "enterprise-feature or csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 429, description = "rate-limited", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the client may retry."))),
(status = 409, description = "consent-required, attempts-exhausted, attempt-in-progress or interview-state-conflict", body = ProblemDetails, content_type = "application/problem+json"),
(status = 422, description = "Invalid input.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 400, description = "malformed-request", body = ProblemDetails, content_type = "application/problem+json"),
(status = 503, description = "Interview service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
))]
pub async fn start(
    access: RoomAccess,
    ApiJson(input): ApiJson<StartAttempt>,
) -> Result<Response, ApiError> {
    access
        .call(RoomOperation::Start(input), StatusCode::CREATED)
        .await
}

#[utoipa::path(post, path = "/v1/interview-room/attempts/{attempt_id}/answers", tag = "interview-room", operation_id = "answerInterviewQuestion",
params(("attempt_id" = String, Path, format = "uuid")),
security(("interviewLink" = [])),
request_body(content = AnswerForm, content_type = "multipart/form-data"),
extensions(("x-enterprise-module" = json!("base"))),
responses(
(status = 200, description = "Answer.", body = Answer, ),
(status = 401, description = "invalid-token", body = ProblemDetails, content_type = "application/problem+json"),
(status = 403, description = "enterprise-feature or csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 429, description = "rate-limited", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the client may retry."))),
(status = 409, description = "attempt-time-over or interview-state-conflict", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the live claim expires. Present only for a live claim."))),
(status = 413, description = "Too large.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 415, description = "Unsupported media type.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 422, description = "media.*", body = ProblemDetails, content_type = "application/problem+json"),
(status = 503, description = "Interview service unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds before retrying after a provider failure or admission saturation."))),
(status = 400, description = "malformed-request", body = ProblemDetails, content_type = "application/problem+json"),
(status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
))]
pub async fn answer(
    access: RoomAccess,
    Path(id): Path<String>,
    State(state): State<AppState>,
    form: Result<Multipart, MultipartRejection>,
) -> Result<Response, ApiError> {
    let id = InterviewAttemptId::from_uuid(path_id(&id)?);
    let form = form.map_err(|_| ApiError::MalformedRequest)?;
    let answer = clip(form, state.clock.as_ref()).await?;
    access
        .call(RoomOperation::Answer(id, answer), StatusCode::OK)
        .await
}

#[utoipa::path(post, path = "/v1/interview-room/attempts/{attempt_id}/end", tag = "interview-room", operation_id = "endInterviewAttempt",
params(("attempt_id" = String, Path, format = "uuid")),
security(("interviewLink" = [])),
extensions(("x-enterprise-module" = json!("base"))),
responses(
(status = 200, description = "End.", body = Attempt, ),
(status = 401, description = "invalid-token", body = ProblemDetails, content_type = "application/problem+json"),
(status = 403, description = "enterprise-feature or csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 429, description = "rate-limited", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the client may retry."))),
(status = 409, description = "interview-state-conflict", body = ProblemDetails, content_type = "application/problem+json"),
(status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 503, description = "Interview service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
))]
pub async fn end(access: RoomAccess, Path(id): Path<String>) -> Result<Response, ApiError> {
    let id = InterviewAttemptId::from_uuid(path_id(&id)?);
    access.call(RoomOperation::End(id), StatusCode::OK).await
}

#[utoipa::path(put, path = "/v1/interview-room/attempts/{attempt_id}/recording", tag = "interview-room", operation_id = "uploadInterviewAttemptRecording",
params(("attempt_id" = String, Path, format = "uuid")),
security(("interviewLink" = [])),
request_body(content = RoomRecording, content_type = "audio/webm"),
extensions(("x-enterprise-module" = json!("base"))),
responses(
(status = 204, description = "Recording.", ),
(status = 401, description = "invalid-token", body = ProblemDetails, content_type = "application/problem+json"),
(status = 403, description = "enterprise-feature or csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 429, description = "rate-limited", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the client may retry."))),
(status = 409, description = "interview-state-conflict", body = ProblemDetails, content_type = "application/problem+json"),
(status = 413, description = "Too large.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 415, description = "Unsupported media type.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 422, description = "media.video_not_allowed", body = ProblemDetails, content_type = "application/problem+json"),
(status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
(status = 503, description = "Interview service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
))]
pub async fn recording(
    access: RoomAccess,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    let id = InterviewAttemptId::from_uuid(path_id(&id)?);
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .ok_or(ApiError::UnsupportedMediaType)?
        .to_owned();
    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|size| size > RECORDING_MAX_BYTES)
    {
        return Err(ApiError::PayloadTooLarge);
    }
    let body = request.into_body().into_data_stream().map(|chunk| {
        chunk.map(|bytes| bytes.to_vec()).map_err(|_| {
            StorageError::Backend(BackendFailure::Io(std::io::ErrorKind::UnexpectedEof))
        })
    });
    let upload = RecordingUpload {
        content_type,
        limit: RECORDING_MAX_BYTES,
        body: Box::pin(body),
    };
    access
        .call(RoomOperation::Recording(id, upload), StatusCode::OK)
        .await
}
