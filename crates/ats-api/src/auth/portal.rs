//! The privacy portal's principal (consent and privacy spec §7.3; ADR 0004 §6).
//!
//! [`PortalContext`] reads only the `__Host-veytor_portal` cookie and refuses a request that
//! carries `Authorization`, as [`crate::auth::AuthContext`] reads only the staff cookie and the
//! Bearer key. Every `/v1/portal/*` route that needs a signed-in candidate takes it, and no other
//! route does, so a portal session never reaches a staff handler and a staff session never
//! reaches a portal handler, whatever cookies the browser holds.

use std::{fmt, sync::Arc};

use ats_core::ai::Clock;
use ats_core::auth::sessions::SessionToken;
use ats_core::portal::{self, PortalAccess, PortalPrincipal};
use ats_core::tenancy::TenantTx;
use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use serde::{Deserialize, Deserializer};
use sqlx::PgPool;
use tokio::sync::OwnedSemaphorePermit;

use crate::admission::wait_for_permit;
use crate::app::AppState;
use crate::error::{ApiError, FieldError};
use crate::renamed;

/// The portal session cookie. It has the staff cookie's attributes.
pub const PORTAL_COOKIE: &str = "__Host-veytor_portal";
/// The name of the portal cookie in 1.0.0, read until 2.0 and cleared with the new one.
pub const OLD_PORTAL_COOKIE: &str = "__Host-talvoro_portal";

/// The `Set-Cookie` values that store `token` and clear the 1.0.0 name (ADR 0019), to be
/// appended, never inserted. The cookie is: `HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`,
/// no `Domain`.
pub fn portal_cookie(token: &SessionToken) -> [HeaderValue; 2] {
    let [_, cleared_old] = cleared_portal_cookies();
    let set = HeaderValue::from_str(&format!(
        "{PORTAL_COOKIE}={}; HttpOnly; Secure; SameSite=Lax; Path=/",
        token.cookie_value()
    ))
    .expect("a base64url token is a valid header value");
    [set, cleared_old]
}

/// The `Set-Cookie` values that clear the portal cookie, under its new and its old name.
pub fn cleared_portal_cookies() -> [HeaderValue; 2] {
    [
        HeaderValue::from_static(
            "__Host-veytor_portal=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0",
        ),
        HeaderValue::from_static(
            "__Host-talvoro_portal=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0",
        ),
    ]
}

/// The cookie of a Fast Apply confirmation session (ADR 0014 A11).
const CONFIRMATION_COOKIE: &str = "__Host-veytor_confirmation";
const OLD_CONFIRMATION_COOKIE: &str = "__Host-talvoro_confirmation";

/// The `Set-Cookie` values that give the browser a confirmation session and clear the 1.0.0 name,
/// to be appended.
pub fn confirmation_cookie(token: &SessionToken) -> [HeaderValue; 2] {
    let [_, cleared_old] = cleared_confirmation_cookies();
    let set = HeaderValue::from_str(&format!(
        "{CONFIRMATION_COOKIE}={}; HttpOnly; Secure; SameSite=Lax; Path=/",
        token.cookie_value()
    ))
    .expect("a base64url token is a valid header value");
    [set, cleared_old]
}

/// The `Set-Cookie` values that clear the confirmation cookie, under its new and its old name.
pub fn cleared_confirmation_cookies() -> [HeaderValue; 2] {
    [
        HeaderValue::from_static(
            "__Host-veytor_confirmation=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0",
        ),
        HeaderValue::from_static(
            "__Host-talvoro_confirmation=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0",
        ),
    ]
}

/// The confirmation session token in the request's cookies.
pub fn confirmation_token(headers: &HeaderMap) -> Option<SessionToken> {
    session_cookie(headers, CONFIRMATION_COOKIE, OLD_CONFIRMATION_COOKIE)
}

/// The portal token in the request's cookies, if one is present and well-formed.
pub fn portal_token(headers: &HeaderMap) -> Option<SessionToken> {
    session_cookie(headers, PORTAL_COOKIE, OLD_PORTAL_COOKIE)
}

fn session_cookie(headers: &HeaderMap, name: &str, old: &str) -> Option<SessionToken> {
    renamed::cookie(headers, name, old).and_then(SessionToken::from_cookie_value)
}

/// The signed-in candidate of a portal request, admitted by [`PortalSession::admit`]. Every
/// portal handler that serves a signed-in candidate opens its [`TenantTx`] through it. The one
/// exception is sign-in, `POST /v1/portal/sessions`: the request carries no cookie yet, so it
/// opens the transaction for the session it has just created.
#[derive(Clone)]
pub struct PortalContext {
    pub principal: PortalPrincipal,
    pool: PgPool,
    clock: Arc<dyn Clock>,
    // Hold admission through the guarded handler transaction as well as authentication.
    admission: Option<Arc<OwnedSemaphorePermit>>,
}

impl fmt::Debug for PortalContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PortalContext")
            .field("principal", &self.principal)
            .field("pool", &self.pool)
            .finish_non_exhaustive()
    }
}

/// Read the reference without rejecting its type during JSON extraction.
/// Missing and non-string values reach the same required-reference check after authentication.
pub(crate) fn deserialize_session_reference<'de, D>(
    deserializer: D,
) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::String(reference) => Some(reference),
        _ => None,
    })
}

impl PortalContext {
    /// Gives the admission back, for a response that outlives the handler's transaction: a slow
    /// client must not hold it. Later transactions take their own.
    pub(crate) fn release_admission(&mut self) {
        self.admission = None;
    }

    /// Check the reference from the displayed overview after revalidating the principal
    /// under the candidate lock, before any action effects.
    pub fn check_session_reference(&self, reference: Option<&str>) -> Result<(), ApiError> {
        let reference = reference.filter(|value| !value.is_empty()).ok_or_else(|| {
            ApiError::Validation(vec![FieldError::new(
                "/session_reference",
                "The portal session reference is required.",
            )])
        })?;
        if reference != self.principal.session_id.to_string() {
            return Err(ApiError::PortalSessionChanged);
        }
        Ok(())
    }

    /// Refuses a session that a phone code opened (`403 identity-check-required`): it never
    /// exports or erases directly (ADR 0010 section 5). It files a request instead.
    pub fn require_link_session(&self) -> Result<(), ApiError> {
        if self.principal.proof.is_phone() {
            return Err(ApiError::IdentityCheckRequired);
        }
        Ok(())
    }

    /// A tenant transaction that revalidates the session and holds the candidate lock.
    pub async fn tenant_tx(&self, access: PortalAccess) -> Result<TenantTx, ApiError> {
        self.principal
            .begin(&self.pool, access, self.clock.as_ref())
            .await?
            .ok_or(ApiError::Unauthenticated)
    }
}

/// The portal cookie of a request, read without any database work and without admission.
///
/// Axum runs request-parts extractors before the body extractor, so an extractor that took an
/// admission permit would hold it while a slow client sends its body. This one only checks the
/// request carries a portal cookie; the handler calls [`PortalSession::admit`] after its body is
/// read, and the permit then covers authentication and the guarded transaction only.
#[derive(Debug)]
pub struct PortalSession {
    token: SessionToken,
}

impl PortalSession {
    /// Reserves admission, then authenticates the session.
    pub async fn admit(self, state: &AppState) -> Result<PortalContext, ApiError> {
        authenticate_token(self.token, state)
            .await?
            .ok_or(ApiError::Unauthenticated)
    }
}

impl FromRequestParts<AppState> for PortalSession {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        _state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if parts.headers.contains_key(AUTHORIZATION) {
            return Err(ApiError::Unauthenticated);
        }
        portal_token(&parts.headers)
            .map(|token| PortalSession { token })
            .ok_or(ApiError::Unauthenticated)
    }
}

/// The portal session of a request that may or may not carry one: `None` without the cookie,
/// with a cookie that no longer authenticates, or with an `Authorization` header (a portal
/// request never carries a Bearer key). Used by portal sign-out, which succeeds either way.
pub async fn optional_portal_session(
    headers: &HeaderMap,
    state: &AppState,
) -> Result<Option<PortalContext>, ApiError> {
    if headers.contains_key(AUTHORIZATION) {
        return Ok(None);
    }
    let Some(token) = portal_token(headers) else {
        return Ok(None);
    };
    authenticate_token(token, state).await
}

async fn authenticate_token(
    token: SessionToken,
    state: &AppState,
) -> Result<Option<PortalContext>, ApiError> {
    let admission = admit_portal_request(state).await?;
    let principal = portal::sessions::authenticate(
        &state.pool,
        &state.digest_keys,
        &token,
        state.clock.as_ref(),
    )
    .await?;
    Ok(principal.map(|principal| PortalContext {
        principal,
        pool: state.pool.clone(),
        clock: state.clock.clone(),
        admission: Some(Arc::new(admission)),
    }))
}

/// Reserves capacity for portal work before it can acquire a shared pool connection. Call it
/// before the handler reads the clock: it can wait.
pub(crate) async fn admit_portal_request(
    state: &AppState,
) -> Result<OwnedSemaphorePermit, ApiError> {
    wait_for_permit(
        &state.portal_admission,
        &state.portal_waiting,
        state.portal_wait,
    )
    .await
}

#[cfg(test)]
mod tests {
    use axum::http::header::COOKIE;

    use super::*;

    #[test]
    fn the_old_portal_cookie_names_count_alone_and_the_new_ones_win() {
        type Read = fn(&HeaderMap) -> Option<SessionToken>;
        for (read, new, old) in [
            (
                portal_token as Read,
                "__Host-veytor_portal",
                "__Host-talvoro_portal",
            ),
            (
                confirmation_token as Read,
                "__Host-veytor_confirmation",
                "__Host-talvoro_confirmation",
            ),
        ] {
            let (current, previous) = (SessionToken::generate(), SessionToken::generate());
            let sent = |value: String| {
                let mut headers = HeaderMap::new();
                headers.append(COOKIE, HeaderValue::from_str(&value).unwrap());
                read(&headers)
            };
            let previous_pair = format!("{old}={}", previous.cookie_value());
            let current_pair = format!("{new}={}", current.cookie_value());
            let both = format!("{previous_pair}; {current_pair}");
            assert_eq!(sent(previous_pair), Some(previous), "{old}");
            assert_eq!(sent(both), Some(current), "{new}");
        }
    }

    #[test]
    fn the_portal_cookie_is_separate_from_the_staff_cookie() {
        let token = SessionToken::generate();
        assert_eq!(
            portal_cookie(&token)[0].to_str().unwrap(),
            format!(
                "__Host-veytor_portal={}; HttpOnly; Secure; SameSite=Lax; Path=/",
                token.cookie_value()
            )
        );
        let mut headers = HeaderMap::new();
        headers.append(
            COOKIE,
            HeaderValue::from_str(&format!("__Host-veytor_session={}", token.cookie_value()))
                .unwrap(),
        );
        assert!(portal_token(&headers).is_none());
        assert!(crate::auth::session_token(&headers).is_some());
        let mut headers = HeaderMap::new();
        headers.append(
            COOKIE,
            HeaderValue::from_str(&format!("{PORTAL_COOKIE}={}", token.cookie_value())).unwrap(),
        );
        assert_eq!(portal_token(&headers), Some(token));
        assert!(crate::auth::session_token(&headers).is_none());
        assert!(
            !cleared_portal_cookies()
                .iter()
                .any(|cookie| cookie.to_str().unwrap().contains("Domain"))
        );
    }
}
