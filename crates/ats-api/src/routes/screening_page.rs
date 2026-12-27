//! The candidate's screening page (async screening spec §7.13). Public: the link's token is the
//! only credential, and every refusal is the same `invalid-token` body.

use ats_core::messaging::page;
use axum::Json;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};

use crate::app::AppState;
use crate::auth::ClientIp;
use crate::error::{ApiError, ProblemDetails};
use crate::screening_contract::{CurrentScreening, ScreeningPageNotice};

#[utoipa::path(
    get, path = "/v1/screening/current", tag = "screening", operation_id = "getCurrentScreening",
    description = "What the screening link of a message shows: the privacy notices, the recorded choice, and whether the screening is open. Public and read only. A link stays readable after its screening has ended.",
    params(("Authorization" = String, Header, description = "`Screening <token>`, from the link.")),
    responses(
        (status = 200, description = "The page of the link's screening.", body = CurrentScreening, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 400, description = "Invalid-token: one body for every refusal.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]
pub async fn get_current_screening(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // The MAC first: a forged token costs no query.
    let session = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Screening "))
        .zip(state.screening.as_ref())
        .and_then(|(token, config)| config.page_key.verify_page_token(token))
        .ok_or(ApiError::InvalidToken)?;
    page::take_ip(&state.pool, ip, state.clock.now())
        .await?
        .map_err(|retry_after| ApiError::RateLimited { retry_after })?;
    let origin = state.auth.public_origin.as_deref().unwrap_or_default();
    let page = page::read(
        &state.pool,
        session,
        origin,
        state.lock_timeout,
        state.clock.now(),
    )
    .await
    .map_err(|error| crate::routes::team::database_error(error, state.lock_timeout))?
    .ok_or(ApiError::InvalidToken)?;
    let body = CurrentScreening {
        organization_name: page.organization_name,
        job_title: page.job_title,
        locale: page.locale.as_str().to_owned(),
        channel: page.channel.as_str().to_owned(),
        open: page.open,
        ai_review: page.ai_review,
        ai_review_refusal: page.ai_review_refusal,
        ai_consents_ended: page
            .ai_consents_ended
            .into_iter()
            .map(|purpose| purpose.as_str().to_owned())
            .collect(),
        notices: page
            .notices
            .into_iter()
            .map(|notice| ScreeningPageNotice {
                kind: notice.kind.to_string(),
                version: notice.version,
                text: notice.text,
            })
            .collect(),
        privacy_portal_url: page.privacy_portal_url,
        privacy_contact_email: page.privacy_contact_email,
    };
    let mut response = Json(body).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}
