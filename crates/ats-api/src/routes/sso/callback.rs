//! The public OIDC callback (ATS-001 §9.2.4).

use std::net::IpAddr;

use ats_core::auth::sessions::SessionToken;
use ats_core::auth::sso::{ConsumedFlow, FlowCookie, SignInFlow};
use ats_core::auth::throttle::LoginThrottle;
use ats_core::auth::validate;
use ats_core::extensions::sso::{CodeExchange, ExchangeError, SsoProvider};
use ats_core::ids::{OrganizationId, UserId};
use axum::Extension;
use axum::extract::{Query, State, rejection::QueryRejection};
use axum::http::header::{CACHE_CONTROL, LOCATION, REFERRER_POLICY, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use utoipa::IntoParams;

use super::{FLOW_COOKIE, OLD_FLOW_COOKIE, callback_uri, provider};
use crate::app::AppState;
use crate::auth::{ClientIp, session_cookie, session_token};
use crate::error::{ApiError, ProblemDetails};
use crate::renamed;
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;

#[derive(Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct CallbackQuery {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}

#[derive(Clone, Copy)]
enum Failure {
    Expired,
    Cancelled,
    Failed(&'static str),
    NoAccount(&'static str),
}

impl Failure {
    fn result(self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
            Self::Failed(_) => "failed",
            Self::NoAccount(_) => "no_account",
        }
    }

    fn reason(self) -> &'static str {
        match self {
            Self::Expired => "flow_invalid",
            Self::Cancelled => "provider_error",
            Self::Failed(reason) | Self::NoAccount(reason) => reason,
        }
    }
}

const INTERNAL_FAILURE: Failure = Failure::Failed("internal_error");

/// Complete a browser OIDC flow and redirect to the application.
#[utoipa::path(
    get,
    path = "/v1/auth/sso/callback",
    extensions(("x-enterprise-module" = json!("sso_saml"))),
    tag = "auth",
    operation_id = "finishSso",
    params(CallbackQuery),
    responses(
        (status = 303, description = "Redirects to the sign-in destination or a sign-in result. Always clears the OIDC flow cookie.",
            headers(("Location" = String, description = "A same-origin redirect path."), ("Set-Cookie" = String, description = "Clears the flow cookie and, on success, sets a session cookie. Each also clears its 1.0.0 name."))),
        (status = 403, description = "Enterprise Feature: OIDC single sign-on requires Enterprise.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn finish_sign_in(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    query: Result<Query<CallbackQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let provider = provider(&state)?;
    let trace_id = trace_id(&request_id);
    let Query(query) = query.unwrap_or_default();
    let (organization_id, outcome) = finish(&state, provider, &headers, query, ip).await;
    let mut response = StatusCode::SEE_OTHER.into_response();
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    for name in [FLOW_COOKIE, OLD_FLOW_COOKIE] {
        headers.append(
            SET_COOKIE,
            HeaderValue::from_str(&format!(
                "{name}=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0"
            ))
            .expect("a cookie name is a valid header value"),
        );
    }
    match outcome {
        Ok((location, user_id, token)) => {
            tracing::info!(
                event = "sso.sign_in.succeeded",
                organization_id = organization_id.map(|id| id.to_string()),
                user_id = %user_id,
                trace_id,
                "security event"
            );
            headers.insert(LOCATION, location);
            for cookie in session_cookie(&token) {
                headers.append(SET_COOKIE, cookie);
            }
        }
        Err(failure) => {
            let result = failure.result();
            tracing::info!(
                event = "sso.sign_in.failed",
                organization_id = organization_id.map(|id| id.to_string()),
                result,
                reason = failure.reason(),
                trace_id,
                "security event"
            );
            let location = format!("/auth/sign-in?sso_error={result}");
            headers.insert(
                LOCATION,
                HeaderValue::from_str(&location).expect("the failure results are fixed ASCII"),
            );
        }
    }
    Ok(response)
}

type Completion = Result<(HeaderValue, UserId, SessionToken), Failure>;

async fn finish(
    state: &AppState,
    provider: &dyn SsoProvider,
    headers: &HeaderMap,
    query: CallbackQuery,
    ip: IpAddr,
) -> (Option<OrganizationId>, Completion) {
    // One instant for the license decision (ADR 0003 §5, A3).
    let started_at = state.clock.now();
    let (Some(cookie), Some(browser_state)) = (flow_cookie(headers), query.state.as_deref()) else {
        return (None, Err(Failure::Expired));
    };
    let flow = match SignInFlow::consume(&state.pool, &cookie, browser_state, &*state.clock).await {
        Ok(SignInFlow::Consumed(flow)) => flow,
        Ok(SignInFlow::Invalid(organization_id)) => {
            return (organization_id, Err(Failure::Expired));
        }
        Err(_) => return (None, Err(INTERNAL_FAILURE)),
    };
    let organization_id = Some(flow.organization_id());
    // Before the provider is contacted or a session is issued: the module may have lapsed since
    // the flow started.
    if !provider.available(flow.organization_id(), started_at) {
        return (organization_id, Err(Failure::Expired));
    }
    if query.error.as_deref() == Some("access_denied") && query.code.is_none() {
        return (organization_id, Err(Failure::Cancelled));
    }

    let throttle = LoginThrottle::new(state.pool.clone());
    let reservation = match throttle.reserve_ip(ip, state.clock.now()).await {
        Ok(Ok(reservation)) => reservation,
        Ok(Err(_)) => return (organization_id, Err(Failure::Failed("rate_limited"))),
        Err(_) => return (organization_id, Err(INTERNAL_FAILURE)),
    };
    let outcome = match (query.error, query.code) {
        (None, Some(code)) if !code.is_empty() => {
            complete(state, provider, headers, flow, &cookie, &code).await
        }
        _ => Err(Failure::Failed("provider_error")),
    };
    if outcome.is_ok() && throttle.release_ip(reservation).await.is_err() {
        tracing::warn!(
            organization_id = organization_id.map(|id| id.to_string()),
            "could not release SSO sign-in reservation"
        );
    }
    (organization_id, outcome)
}

async fn complete(
    state: &AppState,
    provider: &dyn SsoProvider,
    headers: &HeaderMap,
    flow: ConsumedFlow,
    cookie: &FlowCookie,
    code: &str,
) -> Completion {
    let config = flow
        .configuration(&state.pool)
        .await
        .map_err(|_| INTERNAL_FAILURE)?
        .ok_or(Failure::Failed("configuration_changed"))?;
    let exchange_failed = Failure::Failed("token_exchange_failed");
    let keys = state.secrets.as_deref().ok_or(exchange_failed)?;
    let secret = config
        .client_secret(keys, flow.organization_id())
        .map_err(|_| exchange_failed)?;
    let secret = std::str::from_utf8(secret.expose()).map_err(|_| exchange_failed)?;
    let redirect_uri = callback_uri(state).map_err(|_| INTERNAL_FAILURE)?;
    let identity = provider
        .exchange(CodeExchange {
            issuer: &config.issuer,
            client_id: &config.client_id,
            client_secret: secret,
            redirect_uri: &redirect_uri,
            code,
            flow_cookie: cookie,
            now: state.clock.now(),
        })
        .await
        .map_err(|error| match error {
            ExchangeError::TokenExchangeFailed => exchange_failed,
            ExchangeError::IdTokenInvalid => Failure::Failed("id_token_invalid"),
            ExchangeError::NonceMismatch => Failure::Failed("nonce_mismatch"),
        })?;
    let email = identity
        .email
        .as_deref()
        .and_then(|email| validate::email(email).ok())
        .ok_or(Failure::NoAccount("email_missing"))?;
    if identity.email_verified == Some(false) {
        return Err(Failure::NoAccount("email_unverified"));
    }
    let (_, domain) = email
        .rsplit_once('@')
        .ok_or(Failure::NoAccount("domain_not_allowed"))?;
    if !config
        .allowed_email_domains
        .iter()
        .any(|value| value == domain)
    {
        return Err(Failure::NoAccount("domain_not_allowed"));
    }
    let location = HeaderValue::from_str(flow.redirect()).map_err(|_| INTERNAL_FAILURE)?;
    let (user_id, token) = flow
        .sign_in(
            &state.pool,
            &email,
            session_token(headers).as_ref(),
            &*state.clock,
            &state.auth.sessions,
        )
        .await
        .map_err(|_| INTERNAL_FAILURE)?
        .ok_or(Failure::NoAccount("no_active_user"))?;
    Ok((location, user_id, token))
}

fn flow_cookie(headers: &HeaderMap) -> Option<FlowCookie> {
    renamed::cookie(headers, FLOW_COOKIE, OLD_FLOW_COOKIE).and_then(FlowCookie::parse)
}

#[cfg(test)]
mod tests {
    use axum::http::header::COOKIE;

    use super::*;

    #[test]
    fn the_old_flow_cookie_counts_alone_and_the_new_one_wins() {
        let (current, previous) = (FlowCookie::generate(), FlowCookie::generate());
        let sent = |value: String| {
            let mut headers = HeaderMap::new();
            headers.append(COOKIE, HeaderValue::from_str(&value).unwrap());
            flow_cookie(&headers).map(|cookie| cookie.expose().to_owned())
        };
        let previous_pair = format!("__Host-talvoro_sso={}", previous.expose());
        let both = format!("{previous_pair}; __Host-veytor_sso={}", current.expose());
        assert_eq!(sent(previous_pair).as_deref(), Some(previous.expose()));
        assert_eq!(sent(both).as_deref(), Some(current.expose()));
    }
}
