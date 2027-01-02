//! Candidate access by issuance token (assessment spec §7.5).

use std::net::IpAddr;

use ats_core::assessments::credential::AssessmentLinkKey;
use ats_core::assessments::runner::{self, RunnerError, RunnerState, SubmitStatus};
use axum::Json;
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::app::AppState;
use crate::assessment_contract::{StartAssessment, StartConflict, SubmitAssessment};
use crate::auth::ClientIp;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use ats_core::assessments::runner::SavedAnswer;
use ats_core::assessments::scoring::Answer;
use axum::extract::Path;

fn credentials<'a>(
    state: &'a AppState,
    headers: &'a HeaderMap,
) -> Result<(&'a AssessmentLinkKey, &'a str), ApiError> {
    let key = state.assessment_link_key.as_ref().ok_or_else(|| {
        ApiError::service_unavailable(std::io::Error::other("assessment key unavailable"))
    })?;
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let token = values
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Assessment "))
        .filter(|_| values.next().is_none())
        .unwrap_or_default();
    Ok((key, token))
}

fn response<T: Serialize>(state: &AppState, result: Result<T, RunnerError>) -> Response {
    let response = match result {
        Ok(body) => Json(body).into_response(),
        Err(RunnerError::Finalized) => ApiError::AssessmentFinalized.into_response(),
        Err(RunnerError::NotStarted) => ApiError::AssessmentNotStarted.into_response(),
        Err(RunnerError::TimeOver) => ApiError::AssessmentTimeOver.into_response(),
        Err(RunnerError::InvalidAnswer) => ApiError::Validation(vec![FieldError::with_code(
            "",
            "assessment.invalid_answer",
            "Check the answer.",
        )])
        .into_response(),
        Err(RunnerError::Busy) => ApiError::lock_timeout(state.lock_timeout).into_response(),
        Err(RunnerError::NoticeChanged(notice)) => {
            ApiError::AssessmentNoticeChanged(notice).into_response()
        }
        Err(RunnerError::Invalid) => ApiError::SchedulingLinkInvalid.into_response(),
        Err(RunnerError::Limited(retry_after)) => {
            ApiError::RateLimited { retry_after }.into_response()
        }
        Err(RunnerError::Database(error)) => {
            super::team::database_error(error, state.lock_timeout).into_response()
        }
    };
    no_store(response)
}

pub(crate) fn no_store(mut response: Response) -> Response {
    if response.status() == StatusCode::SERVICE_UNAVAILABLE {
        response
            .headers_mut()
            .entry(header::RETRY_AFTER)
            .or_insert(HeaderValue::from_static("1"));
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

async fn read(state: AppState, ip: IpAddr, headers: HeaderMap, status_only: bool) -> Response {
    let (key, token) = match credentials(&state, &headers) {
        Ok(verified) => verified,
        Err(error) => return no_store(error.into_response()),
    };
    if status_only {
        response(
            &state,
            runner::submit_status(&state.pool, key, token, ip, state.lock_timeout).await,
        )
    } else {
        let origin = state.auth.public_origin.as_deref().unwrap_or_default();
        response(
            &state,
            runner::current(&state.pool, key, token, ip, state.lock_timeout, origin).await,
        )
    }
}

#[utoipa::path(
    get, path = "/v1/assessments/current", tag = "assessments", operation_id = "getCurrentAssessment",
    params(("Authorization" = String, Header, description = "Assessment token from the link.")),
    responses(
        (status = 200, description = "The current assessment.", body = RunnerState),
        (status = 401, description = "Invalid token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
    ),
    security(()),
)]
pub async fn current(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> Response {
    read(state, ip, headers, false).await
}

#[utoipa::path(
    get, path = "/v1/assessments/current/submit-status", tag = "assessments", operation_id = "getAssessmentSubmitStatus",
    params(("Authorization" = String, Header, description = "Assessment token from the link.")),
    responses(
        (status = 200, description = "Submission status and server time.", body = SubmitStatus),
        (status = 401, description = "Invalid token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 503, description = "Service unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
    ),
    security(()),
)]
pub async fn submit_status(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> Response {
    read(state, ip, headers, true).await
}

fn runner<'a>(
    state: &'a AppState,
    headers: &'a HeaderMap,
    ip: IpAddr,
) -> Result<runner::Runner<'a>, ApiError> {
    let (key, token) = credentials(state, headers)?;
    Ok(runner::Runner {
        pool: &state.pool,
        key,
        token,
        ip,
        lock_timeout: state.lock_timeout,
        origin: state.auth.public_origin.as_deref().unwrap_or_default(),
    })
}
/// A write whose link token was checked. As an extractor it runs before the path and
/// the body are read, so a refused token answers the one `401` whatever they hold,
/// and counts against the per-IP limit. It answers only `401`, `429` and `503`.
pub struct RunnerLink;

impl FromRequestParts<AppState> for RunnerLink {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let Ok(ClientIp(ip)) = ClientIp::from_request_parts(parts, state).await;
        let (key, token) =
            credentials(state, &parts.headers).map_err(|error| no_store(error.into_response()))?;
        match runner::verify(&state.pool, key, token, ip, state.lock_timeout).await {
            Ok(()) => Ok(Self),
            Err(error @ (RunnerError::Invalid | RunnerError::Limited(_))) => {
                Err(response::<()>(state, Err(error)))
            }
            Err(error) => Err(no_store(
                ApiError::service_unavailable(error).into_response(),
            )),
        }
    }
}

#[utoipa::path(
    post, path = "/v1/assessments/current/start", tag = "assessments", operation_id = "startAssessment",
    params(("Authorization" = String, Header, description = "Assessment token from the link.")),
    request_body = StartAssessment,
    responses(
        (status = 200, description = "Assessment operation successful.", body = RunnerState),
        (status = 401, description = "invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "rate-limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 409, description = "notice-changed or assessment-finalized.", body = StartConflict, content_type = "application/problem+json"),
        (status = 422, description = "Invalid assessment input.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]

pub async fn start(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    _link: RunnerLink,

    input: Result<ApiJson<StartAssessment>, ApiError>,
) -> Response {
    let result = async {
        let runner = runner(&state, &headers, ip)?;
        let ApiJson(input) = input?;
        let queue = state.assessment_jobs().await?;
        Ok::<_, ApiError>(response(
            &state,
            runner
                .start(queue, input.notice_version, &input.notice_sha256)
                .await,
        ))
    }
    .await;
    result.unwrap_or_else(|error| no_store(error.into_response()))
}
#[utoipa::path(
    put, path = "/v1/assessments/current/answers/{item_id}", tag = "assessments", operation_id = "saveAssessmentAnswer",
    params(("Authorization" = String, Header, description = "Assessment token from the link."), ("item_id" = String, Path)),
    request_body = Answer,
    responses(
        (status = 200, description = "Assessment operation successful.", body = SavedAnswer),
        (status = 401, description = "invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "rate-limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 409, description = "assessment-not-started, assessment-time-over or assessment-finalized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid assessment input.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]

pub async fn save(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    _link: RunnerLink,
    Path(item): Path<String>,
    input: Result<ApiJson<Answer>, ApiError>,
) -> Response {
    let result = async {
        let runner = runner(&state, &headers, ip)?;
        let ApiJson(input) = input?;

        Ok::<_, ApiError>(response(&state, runner.save(&item, input).await))
    }
    .await;
    result.unwrap_or_else(|error| no_store(error.into_response()))
}
#[utoipa::path(
    post, path = "/v1/assessments/current/submit", tag = "assessments", operation_id = "submitAssessment",
    params(("Authorization" = String, Header, description = "Assessment token from the link.")),
    request_body = SubmitAssessment,
    responses(
        (status = 200, description = "Assessment operation successful.", body = RunnerState),
        (status = 401, description = "invalid-token.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "rate-limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 503, description = "service-unavailable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "Whole seconds before retry."))),
        (status = 409, description = "assessment-not-started, assessment-time-over or assessment-finalized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid assessment input.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]

pub async fn submit(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    _link: RunnerLink,

    input: Result<ApiJson<SubmitAssessment>, ApiError>,
) -> Response {
    let result = async {
        let runner = runner(&state, &headers, ip)?;
        let ApiJson(input) = input?;

        Ok::<_, ApiError>(response(&state, runner.submit(input.answers).await))
    }
    .await;
    result.unwrap_or_else(|error| no_store(error.into_response()))
}
