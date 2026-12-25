//! The privacy portal's principal (consent and privacy spec §7.3; ADR 0004 §6).
//!
//! [`PortalContext`] reads only the `__Host-talvoro_portal` cookie and refuses a request that
//! carries `Authorization`, as [`crate::auth::AuthContext`] reads only the staff cookie and the
//! Bearer key. Every `/v1/portal/*` route that needs a signed-in candidate takes it, and no other
//! route does, so a portal session never reaches a staff handler and a staff session never
//! reaches a portal handler, whatever cookies the browser holds.

use std::{fmt, sync::Arc, time::Duration};

use ats_core::ai::Clock;
use ats_core::auth::sessions::SessionToken;
use ats_core::portal::{self, PortalAccess, PortalPrincipal};
use ats_core::tenancy::TenantTx;
use axum::extract::FromRequestParts;
use axum::http::header::{AUTHORIZATION, COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use serde::{Deserialize, Deserializer};
use sqlx::PgPool;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::app::AppState;
use crate::error::{ApiError, FieldError};

/// The portal session cookie. It has the staff cookie's attributes.
pub const PORTAL_COOKIE: &str = "__Host-talvoro_portal";

/// The `Set-Cookie` value that stores `token`: `HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`,
/// no `Domain`.
pub fn portal_cookie(token: &SessionToken) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{PORTAL_COOKIE}={}; HttpOnly; Secure; SameSite=Lax; Path=/",
        token.cookie_value()
    ))
    .expect("a base64url token is a valid header value")
}

/// The `Set-Cookie` value that clears the portal cookie.
pub fn cleared_portal_cookie() -> HeaderValue {
    HeaderValue::from_static(
        "__Host-talvoro_portal=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0",
    )
}

/// The cookie of a Fast Apply confirmation session (ADR 0014 A11).
const CONFIRMATION_COOKIE: &str = "__Host-talvoro_confirmation";

/// The `Set-Cookie` value that gives the browser a confirmation session.
pub fn confirmation_cookie(token: &SessionToken) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{CONFIRMATION_COOKIE}={}; HttpOnly; Secure; SameSite=Lax; Path=/",
        token.cookie_value()
    ))
    .expect("a base64url token is a valid header value")
}

/// The `Set-Cookie` value that clears the confirmation cookie.
pub fn cleared_confirmation_cookie() -> HeaderValue {
    HeaderValue::from_static(
        "__Host-talvoro_confirmation=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0",
    )
}

/// The confirmation session token in the request's cookies.
pub fn confirmation_token(headers: &HeaderMap) -> Option<SessionToken> {
    session_cookie(headers, CONFIRMATION_COOKIE)
}

/// The portal token in the request's cookies, if one is present and well-formed.
pub fn portal_token(headers: &HeaderMap) -> Option<SessionToken> {
    session_cookie(headers, PORTAL_COOKIE)
}

fn session_cookie(headers: &HeaderMap, wanted: &str) -> Option<SessionToken> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == wanted)
        .and_then(|(_, value)| SessionToken::from_cookie_value(value.trim()))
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

/// A free permit of `gate` at once. With none free, the caller takes one of the `places` and
/// waits at most `wait`; with no place left either, it is refused at once. The place is free
/// again when this returns or is dropped, as it is when the client disconnects. Nothing here
/// reads the request, so the answer is the same for every account.
async fn wait_for_permit(
    gate: &Arc<Semaphore>,
    places: &Semaphore,
    wait: Duration,
) -> Result<OwnedSemaphorePermit, ApiError> {
    if let Ok(permit) = gate.clone().try_acquire_owned() {
        return Ok(permit);
    }
    let _place = places
        .try_acquire()
        .map_err(ApiError::service_unavailable)?;
    tokio::time::timeout(wait, gate.clone().acquire_owned())
        .await
        .map_err(ApiError::service_unavailable)?
        .map_err(ApiError::service_unavailable)
}

#[cfg(test)]
mod tests {
    use tokio::time::Instant;

    use super::*;

    const WAIT: Duration = Duration::from_secs(2);

    fn waiter(
        gate: &Arc<Semaphore>,
        places: &Arc<Semaphore>,
    ) -> tokio::task::JoinHandle<Result<OwnedSemaphorePermit, ApiError>> {
        let (gate, places) = (gate.clone(), places.clone());
        tokio::spawn(async move { wait_for_permit(&gate, &places, WAIT).await })
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiting_request_takes_the_permit_that_comes_back_in_time() {
        let (gate, places) = (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(1)));
        let held = gate.clone().try_acquire_owned().unwrap();
        let waiting = waiter(&gate, &places);
        tokio::task::yield_now().await;
        tokio::time::advance(WAIT - Duration::from_millis(1)).await;
        assert!(!waiting.is_finished());
        drop(held);
        let permit = waiting.await.unwrap();
        assert!(permit.is_ok());
        assert_eq!(places.available_permits(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_ends_after_its_bound_and_gives_the_place_back() {
        let (gate, places) = (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(1)));
        let _held = gate.clone().try_acquire_owned().unwrap();
        let started = Instant::now();
        let refused = wait_for_permit(&gate, &places, WAIT).await;
        assert!(matches!(refused, Err(ApiError::ServiceUnavailable(_))));
        assert_eq!(started.elapsed(), WAIT);
        assert_eq!(places.available_permits(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_with_no_free_place_is_refused_at_once() {
        let (gate, places) = (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(1)));
        let _held = gate.clone().try_acquire_owned().unwrap();
        let waiting = waiter(&gate, &places);
        tokio::task::yield_now().await;
        let started = Instant::now();
        let refused = wait_for_permit(&gate, &places, WAIT).await;
        assert!(matches!(refused, Err(ApiError::ServiceUnavailable(_))));
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert!(!waiting.is_finished());
        waiting.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_wait_gives_its_place_back() {
        let (gate, places) = (Arc::new(Semaphore::new(1)), Arc::new(Semaphore::new(1)));
        let _held = gate.clone().try_acquire_owned().unwrap();
        let waiting = waiter(&gate, &places);
        tokio::task::yield_now().await;
        assert_eq!(places.available_permits(), 0);
        waiting.abort();
        assert!(
            waiting
                .await
                .err()
                .is_some_and(|error| error.is_cancelled())
        );
        assert_eq!(places.available_permits(), 1);
    }

    #[test]
    fn the_portal_cookie_is_separate_from_the_staff_cookie() {
        let token = SessionToken::generate();
        assert_eq!(
            portal_cookie(&token).to_str().unwrap(),
            format!(
                "__Host-talvoro_portal={}; HttpOnly; Secure; SameSite=Lax; Path=/",
                token.cookie_value()
            )
        );
        let mut headers = HeaderMap::new();
        headers.append(
            COOKIE,
            HeaderValue::from_str(&format!("__Host-talvoro_session={}", token.cookie_value()))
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
        assert!(!cleared_portal_cookie().to_str().unwrap().contains("Domain"));
    }
}
