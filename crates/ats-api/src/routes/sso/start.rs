//! The public OIDC start endpoint (ATS-001 §9.2.3).

use ats_core::auth::sso::{FLOW_LIFETIME, FlowCookie, RedirectPath, start_configuration};
use ats_core::auth::throttle::LoginThrottle;
use ats_core::auth::validate;
use ats_core::extensions::sso::DiscoveryMode;
use axum::extract::{FromRequest, Request, State};
use axum::http::header::{CACHE_CONTROL, SET_COOKIE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{CLEARED_OLD_FLOW_COOKIE, FLOW_COOKIE, callback_uri, provider};
use crate::app::AppState;
use crate::auth::ClientIp;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StartSso {
    pub organization_slug: String,
    pub email: String,
    /// A path on this API's public origin. Defaults to `/`.
    #[serde(default)]
    pub redirect: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct SsoAuthorization {
    pub authorization_url: String,
}

/// Begin an OIDC sign-in for an organization and allowed email domain.
#[utoipa::path(
    post,
    path = "/v1/auth/sso/start",
    extensions(("x-enterprise-module" = json!("sso_saml"))),
    tag = "auth",
    operation_id = "startSso",
    request_body = StartSso,
    responses(
        (status = 200, description = "The browser must visit the authorization URL.", body = SsoAuthorization,
            headers(("Set-Cookie" = String, description = "The short-lived OIDC flow cookie. Also clears `__Host-talvoro_sso` of 1.0.0."))),
        (status = 400, description = "SSO Not Available for this organization and email domain.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "CSRF Rejected or Enterprise Feature.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "The sign-in input is invalid.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Too many sign-in failures for this IP address.", body = ProblemDetails, content_type = "application/problem+json",
            headers(("Retry-After" = u64, description = "Seconds until the limit resets."))),
        (status = 502, description = "SSO Provider Unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn start_sign_in(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ClientIp(client_ip): ClientIp,
    request: Request,
) -> Result<Response, ApiError> {
    let provider = provider(&state)?;
    // One instant for the license decision (ADR 0003 §5, A3).
    let started_at = state.clock.now();
    let ApiJson(input) = ApiJson::<StartSso>::from_request(request, &state).await?;
    let slug = validate::normalize_slug(&input.organization_slug);
    let slug = validate::slug(&slug).map_err(|err| {
        ApiError::Validation(vec![FieldError::with_code(
            "/organization_slug",
            format!("organization_slug.{}", err.code()),
            err.to_string(),
        )])
    })?;
    let email = validate::email(&input.email).map_err(|err| {
        ApiError::Validation(vec![FieldError::with_code(
            "/email",
            "email.invalid",
            err.to_string(),
        )])
    })?;
    let redirect = RedirectPath::parse(input.redirect.as_deref()).map_err(|err| {
        ApiError::Validation(vec![FieldError::with_code(
            "/redirect",
            "redirect.invalid",
            err.to_string(),
        )])
    })?;
    let redirect_uri = callback_uri(&state)?;

    let throttle = LoginThrottle::new(state.pool.clone());
    let reservation = throttle
        .reserve_ip(client_ip, state.clock.now())
        .await?
        .map_err(|limit| ApiError::RateLimited {
            retry_after: limit.retry_after,
        })?;
    let result = async {
        let (_, domain) = email.rsplit_once('@').ok_or(ApiError::SsoNotAvailable)?;
        let configured = start_configuration(&state.pool, &slug)
            .await?
            .ok_or(ApiError::SsoNotAvailable)?;
        // A public route reveals no license: without the module the organization answers as
        // one with no enabled configuration.
        if !provider.available(configured.organization_id(), started_at) {
            return Err(ApiError::SsoNotAvailable);
        }
        let configuration = configured.provider();
        if !configuration
            .allowed_email_domains
            .iter()
            .any(|allowed| allowed == domain)
        {
            return Err(ApiError::SsoNotAvailable);
        }
        if !state.secrets.as_deref().is_some_and(|keys| {
            configuration
                .client_secret(keys, configured.organization_id())
                .is_ok()
        }) {
            tracing::info!(
                event = "sso.start.failed",
                organization_id = %configured.organization_id(),
                reason = "client_secret_unavailable",
                trace_id = trace_id(&request_id),
                "security event"
            );
            return Err(ApiError::SsoProviderUnavailable);
        }
        let mut endpoint = provider
            .discover(
                &configuration.issuer,
                DiscoveryMode::Cached,
                state.clock.now(),
            )
            .await
            .map_err(|_| ApiError::SsoProviderUnavailable)?;

        let cookie = FlowCookie::generate();
        if !configured
            .begin(&state.pool, &cookie, &redirect, state.clock.now())
            .await?
        {
            return Err(ApiError::SsoNotAvailable);
        }

        let browser_state = cookie.state();
        let nonce = cookie.nonce();
        let challenge = cookie.pkce_challenge();
        let parameters = [
            ("response_type", "code"),
            ("client_id", configuration.client_id.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("scope", "openid email profile"),
            ("state", browser_state.as_str()),
            ("nonce", nonce.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("login_hint", email.as_str()),
        ];
        let provider_parameters: Vec<_> = endpoint
            .query_pairs()
            .filter(|(key, _)| !parameters.iter().any(|(reserved, _)| key == *reserved))
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        endpoint
            .query_pairs_mut()
            .clear()
            .extend_pairs(provider_parameters)
            .extend_pairs(parameters);
        let mut response = (
            StatusCode::OK,
            Json(SsoAuthorization {
                authorization_url: endpoint.into(),
            }),
        )
            .into_response();
        let cookie = format!(
            "{FLOW_COOKIE}={}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age={}",
            cookie.expose(),
            FLOW_LIFETIME.as_secs()
        );
        response.headers_mut().append(
            SET_COOKIE,
            HeaderValue::from_str(&cookie).expect("the flow cookie is base64url and fixed ASCII"),
        );
        response.headers_mut().append(
            SET_COOKIE,
            HeaderValue::from_static(CLEARED_OLD_FLOW_COOKIE),
        );
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        Ok(response)
    }
    .await;
    if !matches!(result, Err(ApiError::SsoNotAvailable)) {
        throttle.release_ip(reservation).await?;
    }
    result
}
