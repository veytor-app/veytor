//! Candidate access by issuance token (assessment spec §7.5).

use std::net::IpAddr;

use ats_core::assessments::credential::AssessmentLinkKey;
use ats_core::assessments::runner::{self, RunnerError, RunnerState, SubmitStatus};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use crate::app::AppState;
use crate::auth::ClientIp;
use crate::error::{ApiError, ProblemDetails};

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

fn no_store(mut response: Response) -> Response {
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
