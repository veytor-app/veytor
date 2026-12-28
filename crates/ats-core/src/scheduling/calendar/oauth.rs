//! The OAuth 2.0 authorization code flow with PKCE (spec §7.2, ADR 0023 A1).
//!
//! No provider text and no URL crosses an error, and no token, code, or verifier is logged.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use reqwest::Url;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::ai::Clock;
use crate::secret::Secret;

use crate::ai::BoxFuture;
use crate::ids::{CalendarConnectionId, ScheduledEventId};

use super::adapters::{google, is_loopback, microsoft};
use super::api::{Access, Api};
use super::id_token::{self, Claims, Expected, IssuerRule, PublicKey};
use super::{
    AuthorizationRequest, CALL_DEADLINE, CalendarError, CalendarProvider, CodeExchange, Credential,
    Grant, Interval, NewEvent, ProviderEvent, ProviderEventId, ProviderKind, ReconnectReason,
};

/// The largest body read from a provider.
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// How long a key set is cached.
const KEYS_SECONDS: i64 = 3600;
/// The shortest interval between two fetches for an unknown key ID.
const UNKNOWN_KEY_SECONDS: i64 = 60;

/// What sets one provider's flow apart.
pub(crate) struct Dialect {
    pub kind: ProviderKind,
    pub scopes: &'static str,
    pub required_scopes: &'static [&'static str],
    pub authorization_parameters: &'static [(&'static str, &'static str)],
    pub scope_prefix: &'static str,
    pub identity: fn(&Claims) -> Option<Identity>,
}

pub(crate) struct Identity {
    pub provider_account_id: String,
    pub account_email: Option<String>,
}

/// One provider's client registration and endpoints.
#[derive(Clone)]
pub struct ProviderSettings {
    pub(crate) dialect: &'static Dialect,
    pub(crate) client_id: String,
    pub(crate) client_secret: Secret<String>,
    pub(crate) authorization_url: Url,
    pub(crate) token_url: String,
    pub(crate) keys_url: String,
    pub(crate) revocation_url: Option<String>,
    pub(crate) issuer: IssuerRule,
    /// The host of the calendar API.
    pub(crate) api_url: String,
}

impl fmt::Debug for ProviderSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderSettings")
            .field("authorization_url", &self.authorization_url.as_str())
            .finish_non_exhaustive()
    }
}

/// An access token and, when the provider sent one, a new refresh token.
#[derive(Debug)]
pub struct AccessGrant {
    pub access_token: Secret<String>,
    pub expires_in: Duration,
    pub refresh_token: Option<Secret<String>>,
}

/// Why a refresh token did not give an access token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    /// `invalid_grant`: the user has to connect again.
    #[error("the provider refused the refresh token")]
    Revoked,
    /// The deployment's client is wrong; no user's connection is at fault.
    #[error("the provider refused the deployment's OAuth client")]
    ClientRefused,
    #[error("the provider refused the token request")]
    Rejected,
    #[error("the provider could not be reached")]
    Retryable,
}

impl From<TokenError> for CalendarError {
    fn from(error: TokenError) -> Self {
        match error {
            TokenError::Revoked => Self::NeedsReconnect {
                reason: ReconnectReason::TokenRevoked,
            },
            TokenError::ClientRefused => Self::Permanent {
                code: "calendar.client_refused",
            },
            TokenError::Rejected => Self::Permanent {
                code: "calendar.request_refused",
            },
            TokenError::Retryable => Self::Retryable,
        }
    }
}

const EXCHANGE_FAILED: CalendarError = CalendarError::Permanent {
    code: "exchange_failed",
};

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("the calendar HTTP client cannot be built")]
pub struct SetupError;

/// The challenge of a PKCE verifier, method `S256`.
pub fn code_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[derive(Default)]
struct KeyCache {
    keys: Vec<PublicKey>,
    fetched_at: Option<Timestamp>,
    unknown_key_fetch_at: Option<Timestamp>,
}

/// How long before its expiry an access token is no longer used.
const EXPIRY_MARGIN_SECONDS: i64 = 60;

/// The access token of one connection, for one stored-token version. The lock is held over a
/// refresh, so concurrent callers share it.
type Slot = Arc<tokio::sync::Mutex<Option<CachedAccess>>>;

/// Whether a call holds the slot. A call takes its clone under the map's lock, so for a caller
/// that holds that lock the answer `false` stays true until it lets go.
fn in_use(slot: &Slot) -> bool {
    Arc::strong_count(slot) > 1
}

struct CachedAccess {
    token_version: i64,
    /// The refresh token that the refresh which made `access` returned: a provider that rotates
    /// on every refresh (Microsoft) has it stored under a new version before the next call.
    rotated: Option<Secret<String>>,
    expires_at: Timestamp,
    access: Arc<Access>,
}

/// One provider: its OAuth flow and its calendar API.
pub struct OAuthClient {
    settings: ProviderSettings,
    http: reqwest::Client,
    clock: Arc<dyn Clock>,
    keys: tokio::sync::Mutex<KeyCache>,
    /// In memory only (ADR 0023 A1).
    access: Mutex<HashMap<CalendarConnectionId, Slot>>,
}

impl fmt::Debug for OAuthClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.settings.fmt(f)
    }
}

impl OAuthClient {
    /// The client follows no redirect. It honours the proxy variables, except for a loopback
    /// endpoint, which a proxy must never receive.
    pub fn new(settings: ProviderSettings, clock: Arc<dyn Clock>) -> Result<Self, SetupError> {
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("veytor/", env!("CARGO_PKG_VERSION")));
        let loopback = |url: &str| Url::parse(url).is_ok_and(|url| is_loopback(&url));
        if loopback(&settings.token_url) || loopback(&settings.api_url) {
            builder = builder.no_proxy();
        }
        Ok(Self {
            settings,
            http: builder.build().map_err(|_| SetupError)?,
            clock,
            keys: tokio::sync::Mutex::default(),
            access: Mutex::default(),
        })
    }

    async fn exchange(&self, exchange: &CodeExchange) -> Result<Grant, CalendarError> {
        let body = self
            .token_request(&[
                ("grant_type", "authorization_code"),
                ("code", exchange.code.expose()),
                ("code_verifier", exchange.code_verifier.expose()),
                ("redirect_uri", &exchange.redirect_uri),
            ])
            .await
            .map_err(|_| EXCHANGE_FAILED)?;
        let text = |name| body.get(name).and_then(Value::as_str);
        let id_token = text("id_token").ok_or(EXCHANGE_FAILED)?;
        let claims = self
            .verify_id_token(id_token, exchange.nonce.expose(), exchange.now)
            .await
            .ok_or(EXCHANGE_FAILED)?;
        let identity = (self.settings.dialect.identity)(&claims).ok_or(EXCHANGE_FAILED)?;
        let granted_scopes: Vec<String> = text("scope")
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if !self.has_required_scopes(&granted_scopes) {
            return Err(CalendarError::Permanent {
                code: "scope_missing",
            });
        }
        let refresh_token = text("refresh_token")
            .filter(|token| !token.is_empty())
            .ok_or(EXCHANGE_FAILED)?;
        Ok(Grant {
            refresh_token: Secret::new(refresh_token.to_owned()),
            granted_scopes,
            provider_account_id: identity.provider_account_id,
            account_email: identity.account_email,
        })
    }

    /// The connection's slot. Every other slot that no call holds and that has no live token is
    /// dropped on the way.
    fn slot(&self, connection_id: CalendarConnectionId) -> Slot {
        let now = self.clock.now();
        let mut access = self.access.lock().unwrap_or_else(PoisonError::into_inner);
        access.retain(|_, slot| {
            in_use(slot)
                || slot.try_lock().is_ok_and(|cached| {
                    cached
                        .as_ref()
                        .is_some_and(|cached| now < cached.expires_at)
                })
        });
        access.entry(connection_id).or_default().clone()
    }

    /// Drops the connection's cached token, unless a call holds its slot: such a slot goes
    /// once its token expired.
    fn forget(&self, connection_id: CalendarConnectionId) {
        let mut access = self.access.lock().unwrap_or_else(PoisonError::into_inner);
        if access.get(&connection_id).is_some_and(|slot| !in_use(slot)) {
            access.remove(&connection_id);
        }
    }

    /// The cached access token of the credential's stored token, or a new one. A rotated
    /// refresh token goes into the credential as soon as the provider answers.
    async fn access(&self, credential: &Credential) -> Result<Arc<Access>, CalendarError> {
        let slot = self.slot(credential.connection_id);
        let mut cached = slot.lock().await;
        let now = self.clock.now();
        if let Some(cached) = cached.as_ref()
            && (cached.token_version == credential.token_version
                || cached
                    .rotated
                    .as_ref()
                    .is_some_and(|rotated| rotated.expose() == credential.refresh_token.expose()))
            && now < cached.expires_at
        {
            return Ok(cached.access.clone());
        }
        let grant = self.refresh(&credential.refresh_token).await?;
        if let Some(token) = &grant.refresh_token {
            credential.rotate(token.clone());
        }
        let lifetime = i64::try_from(grant.expires_in.as_secs()).unwrap_or(0);
        let expires_at = Timestamp::from_second(
            now.as_second()
                .saturating_add(lifetime)
                .saturating_sub(EXPIRY_MARGIN_SECONDS),
        )
        .unwrap_or(now);
        let access = Arc::new(Access {
            token: grant.access_token,
            mailbox: Default::default(),
        });
        *cached = Some(CachedAccess {
            token_version: credential.token_version,
            rotated: grant.refresh_token,
            expires_at,
            access: access.clone(),
        });
        Ok(access)
    }

    /// One calendar call, token refresh included, within [`CALL_DEADLINE`].
    async fn calendar_call<'a, T>(
        &'a self,
        credential: &'a Credential,
        call: impl FnOnce(Api<'a>) -> BoxFuture<'a, Result<T, CalendarError>> + Send,
    ) -> Result<T, CalendarError> {
        tokio::time::timeout(CALL_DEADLINE, async {
            let access = self.access(credential).await?;
            let unauthorized = Arc::new(AtomicBool::new(false));
            let api = Api {
                http: &self.http,
                base: &self.settings.api_url,
                access,
                unauthorized: unauthorized.clone(),
            };
            let result = call(api).await;
            if unauthorized.load(Ordering::Relaxed) {
                *self.slot(credential.connection_id).lock().await = None;
            }
            result
        })
        .await
        .unwrap_or(Err(CalendarError::Retryable))
    }

    fn has_required_scopes(&self, granted: &[String]) -> bool {
        let dialect = self.settings.dialect;
        dialect.required_scopes.iter().all(|required| {
            granted.iter().any(|scope| {
                let name = scope.strip_prefix(dialect.scope_prefix).unwrap_or(scope);
                name.eq_ignore_ascii_case(required)
            })
        })
    }

    pub async fn refresh(&self, refresh_token: &Secret<String>) -> Result<AccessGrant, TokenError> {
        let parameters = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.expose().as_str()),
        ];
        let body = tokio::time::timeout(CALL_DEADLINE, self.token_request(&parameters))
            .await
            .map_err(|_| TokenError::Retryable)??;
        let text = |name| {
            body.get(name)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(|value| Secret::new(value.to_owned()))
        };
        Ok(AccessGrant {
            access_token: text("access_token").ok_or(TokenError::Retryable)?,
            expires_in: Duration::from_secs(
                body.get("expires_in").and_then(Value::as_u64).unwrap_or(0),
            ),
            refresh_token: text("refresh_token"),
        })
    }

    /// Revokes the refresh token, best effort. Does nothing for a provider without a
    /// revocation endpoint (Microsoft).
    async fn revoke_token(&self, refresh_token: &Secret<String>) -> Result<(), TokenError> {
        let Some(url) = &self.settings.revocation_url else {
            return Ok(());
        };
        let response = self
            .http
            .post(url)
            .form(&[("token", refresh_token.expose())])
            .timeout(CALL_DEADLINE)
            .send()
            .await
            .map_err(|_| TokenError::Retryable)?;
        match response.status() {
            status if status.is_success() => Ok(()),
            status if status.is_server_error() || status.as_u16() == 429 => {
                Err(TokenError::Retryable)
            }
            _ => Err(TokenError::Rejected),
        }
    }

    async fn token_request(&self, parameters: &[(&str, &str)]) -> Result<Value, TokenError> {
        let mut form = parameters.to_vec();
        form.push(("client_id", &self.settings.client_id));
        form.push(("client_secret", self.settings.client_secret.expose()));
        let response = self
            .http
            .post(&self.settings.token_url)
            .form(&form)
            .send()
            .await
            .map_err(|_| TokenError::Retryable)?;
        let status = response.status();
        let body = read_bounded(response).await.ok_or(TokenError::Retryable)?;
        let body: Option<Value> = serde_json::from_slice(&body).ok();
        if status.is_success() {
            return body.ok_or(TokenError::Retryable);
        }
        if status.is_server_error() || status.as_u16() == 429 {
            return Err(TokenError::Retryable);
        }
        match body.as_ref().and_then(|body| body.get("error")?.as_str()) {
            Some("invalid_grant") => Err(TokenError::Revoked),
            Some("invalid_client" | "unauthorized_client") => {
                tracing::error!("the calendar provider refused the deployment's OAuth client");
                Err(TokenError::ClientRefused)
            }
            _ => Err(TokenError::Rejected),
        }
    }

    async fn verify_id_token(&self, token: &str, nonce: &str, now: Timestamp) -> Option<Claims> {
        let token = id_token::parse(token)?;
        let key = self.key(&token.kid).await?;
        token.verify(
            &key,
            &Expected {
                issuer: &self.settings.issuer,
                client_id: &self.settings.client_id,
                nonce,
                now,
            },
        )
    }

    /// The key `kid` from the cached set. The set is fetched when it is older than an hour,
    /// and for an unknown `kid` at most once a minute. The lock is held over the fetch, so
    /// concurrent callers share it.
    async fn key(&self, kid: &str) -> Option<PublicKey> {
        let mut cache = self.keys.lock().await;
        let now = self.clock.now();
        let within = |at: Option<Timestamp>, seconds| {
            at.is_some_and(|at| now.as_second() - at.as_second() < seconds)
        };
        let fresh = within(cache.fetched_at, KEYS_SECONDS);
        let known = cache.keys.iter().find(|key| key.kid == kid);
        if fresh {
            if let Some(key) = known {
                return Some(key.clone());
            }
            if within(cache.unknown_key_fetch_at, UNKNOWN_KEY_SECONDS) {
                return None;
            }
            cache.unknown_key_fetch_at = Some(now);
        }
        let response = self.http.get(&self.settings.keys_url).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        cache.keys = id_token::parse_key_set(&read_bounded(response).await?)?;
        cache.fetched_at = Some(now);
        cache.keys.iter().find(|key| key.kid == kid).cloned()
    }
}

impl CalendarProvider for OAuthClient {
    fn kind(&self) -> ProviderKind {
        self.settings.dialect.kind
    }

    fn authorization_url(&self, request: &AuthorizationRequest) -> Url {
        let dialect = self.settings.dialect;
        let mut url = self.settings.authorization_url.clone();
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.settings.client_id)
            .append_pair("redirect_uri", &request.redirect_uri)
            .append_pair("scope", dialect.scopes)
            .append_pair("state", request.state.expose())
            .append_pair("nonce", request.nonce.expose())
            .append_pair("code_challenge", &request.code_challenge)
            .append_pair("code_challenge_method", "S256")
            .extend_pairs(dialect.authorization_parameters);
        url
    }

    fn exchange_code<'a>(
        &'a self,
        exchange: &'a CodeExchange,
    ) -> BoxFuture<'a, Result<Grant, CalendarError>> {
        Box::pin(async move {
            tokio::time::timeout(CALL_DEADLINE, self.exchange(exchange))
                .await
                .unwrap_or(Err(CalendarError::Retryable))
        })
    }

    fn free_busy<'a>(
        &'a self,
        credential: &'a Credential,
        window: Interval,
    ) -> BoxFuture<'a, Result<Vec<Interval>, CalendarError>> {
        let kind = self.settings.dialect.kind;
        Box::pin(self.calendar_call(credential, move |api| match kind {
            ProviderKind::Google => Box::pin(async move { google::free_busy(&api, window).await }),
            ProviderKind::Microsoft => {
                Box::pin(async move { microsoft::free_busy(&api, window).await })
            }
        }))
    }

    fn create_event<'a>(
        &'a self,
        credential: &'a Credential,
        event: &'a NewEvent,
    ) -> BoxFuture<'a, Result<ProviderEvent, CalendarError>> {
        let kind = self.settings.dialect.kind;
        Box::pin(self.calendar_call(credential, move |api| match kind {
            ProviderKind::Google => {
                Box::pin(async move { google::create_event(&api, event).await })
            }
            ProviderKind::Microsoft => {
                Box::pin(async move { microsoft::create_event(&api, event).await })
            }
        }))
    }

    fn find_event<'a>(
        &'a self,
        credential: &'a Credential,
        scheduled_event_id: ScheduledEventId,
    ) -> BoxFuture<'a, Result<Option<ProviderEvent>, CalendarError>> {
        let kind = self.settings.dialect.kind;
        Box::pin(self.calendar_call(credential, move |api| match kind {
            ProviderKind::Google => {
                Box::pin(async move { google::find_event(&api, scheduled_event_id).await })
            }
            ProviderKind::Microsoft => {
                Box::pin(async move { microsoft::find_event(&api, scheduled_event_id).await })
            }
        }))
    }

    fn delete_event<'a>(
        &'a self,
        credential: &'a Credential,
        event: &'a ProviderEventId,
    ) -> BoxFuture<'a, Result<(), CalendarError>> {
        let kind = self.settings.dialect.kind;
        Box::pin(self.calendar_call(credential, move |api| match kind {
            ProviderKind::Google => {
                Box::pin(async move { google::delete_event(&api, event).await })
            }
            ProviderKind::Microsoft => {
                Box::pin(async move { microsoft::delete_event(&api, event).await })
            }
        }))
    }

    fn purge_event<'a>(
        &'a self,
        credential: &'a Credential,
        event: &'a ProviderEventId,
    ) -> BoxFuture<'a, Result<(), CalendarError>> {
        let kind = self.settings.dialect.kind;
        Box::pin(self.calendar_call(credential, move |api| match kind {
            ProviderKind::Google => Box::pin(async move { google::purge_event(&api, event).await }),
            ProviderKind::Microsoft => {
                Box::pin(async move { microsoft::delete_event(&api, event).await })
            }
        }))
    }

    fn revoke<'a>(
        &'a self,
        credential: &'a Credential,
    ) -> BoxFuture<'a, Result<(), CalendarError>> {
        Box::pin(async move {
            self.forget(credential.connection_id);
            Ok(self.revoke_token(&credential.refresh_token).await?)
        })
    }
}

pub(super) async fn read_bounded(mut response: reqwest::Response) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > MAX_BODY_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::ManualClock;

    fn client() -> OAuthClient {
        let settings = microsoft::settings(|name: &str| {
            (!name.ends_with("_BASE_URL")).then(|| "value".to_owned())
        })
        .expect("valid settings")
        .expect("configured");
        let clock = Arc::new(ManualClock::new(Timestamp::UNIX_EPOCH));
        OAuthClient::new(settings, clock).expect("client")
    }

    /// A slot that no call holds, with a token that is used until `expires_at`.
    fn cache(client: &OAuthClient, expires_at: i64) -> CalendarConnectionId {
        let connection_id = CalendarConnectionId::new();
        *client.slot(connection_id).try_lock().expect("unused") = Some(CachedAccess {
            token_version: 1,
            rotated: None,
            expires_at: Timestamp::from_second(expires_at).expect("an instant"),
            access: Arc::new(Access {
                token: Secret::new("access".to_owned()),
                mailbox: Default::default(),
            }),
        });
        connection_id
    }

    fn cached(client: &OAuthClient) -> Vec<CalendarConnectionId> {
        client
            .access
            .lock()
            .expect("cache")
            .keys()
            .copied()
            .collect()
    }

    #[test]
    fn a_slot_without_a_live_token_goes_unless_a_call_holds_it() {
        let client = client();
        let live = cache(&client, 1);
        let expired = cache(&client, 0);
        let held_id = CalendarConnectionId::new();
        let held = client.slot(held_id);

        client.slot(CalendarConnectionId::new());

        assert!(cached(&client).contains(&live));
        assert!(!cached(&client).contains(&expired));
        // The same slot, so a second call waits for the first one's refresh.
        assert!(Arc::ptr_eq(&held, &client.slot(held_id)));
    }

    #[tokio::test]
    async fn a_revoked_connection_leaves_no_token_behind() {
        let client = client();
        let removed = cache(&client, 1);
        let kept = cache(&client, 1);
        let credential = Credential::new(removed, 1, Secret::new("refresh".to_owned()));

        // Microsoft has no revocation endpoint, so nothing is sent.
        client.revoke(&credential).await.expect("revoke");

        assert_eq!(cached(&client), [kept]);
    }

    #[test]
    fn the_challenge_matches_the_rfc_7636_example() {
        assert_eq!(
            code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
