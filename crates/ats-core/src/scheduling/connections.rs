//! The connect flow of a calendar (spec §7.3, ADR 0023 A2).
//!
//! The browser holds one random cookie, from which the state and the nonce are derived. The PKCE
//! verifier is not derived from it: it is random, stays on the server, and is stored encrypted.

use std::collections::BTreeMap;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::{SignedDuration, Timestamp};
use reqwest::Url;
use ring::hmac;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::UserStatus;
use crate::auth::api_keys::Guard;
use crate::auth::link_token::LinkToken;
use crate::auth::sessions::SessionPrincipal;
use crate::db::DbError;
use crate::repo;
use crate::repo::calendar_connections::NewRequest;
use crate::scheduling::calendar::{
    AuthorizationRequest, CalendarProvider, ProviderKind, code_challenge,
};
use crate::secret::Secret;
use crate::secrets::{EncryptError, SecretContext, SecretKeys};
use crate::tenancy::TenantTx;

/// How long one authorization request can be completed.
pub const REQUEST_LIFETIME: SignedDuration = SignedDuration::from_mins(10);

/// The providers this deployment has a client for.
#[derive(Clone, Default)]
pub struct CalendarProviders(BTreeMap<ProviderKind, Arc<dyn CalendarProvider>>);

impl CalendarProviders {
    pub fn insert(&mut self, provider: Arc<dyn CalendarProvider>) {
        self.0.insert(provider.kind(), provider);
    }

    pub fn get(&self, kind: ProviderKind) -> Option<&Arc<dyn CalendarProvider>> {
        self.0.get(&kind)
    }

    pub fn kinds(&self) -> impl Iterator<Item = ProviderKind> + '_ {
        self.0.keys().copied()
    }
}

/// The browser's cookie of one authorization request. `Debug` never shows it.
#[derive(Debug)]
pub struct ConnectCookie(LinkToken);

impl ConnectCookie {
    pub fn generate() -> Self {
        Self(LinkToken::generate())
    }

    pub fn parse(value: &str) -> Option<Self> {
        LinkToken::parse(value).map(Self)
    }

    /// The browser representation, used only to write the cookie.
    pub fn expose(&self) -> &str {
        self.0.expose()
    }

    /// The only value derived from the cookie that is stored.
    pub fn lookup_key(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"veytor-calendar-oauth\0");
        hash.update(self.expose().as_bytes());
        hash.finalize().into()
    }

    pub fn state(&self) -> String {
        self.derive(b"veytor-calendar-oauth.state")
    }

    pub fn nonce(&self) -> String {
        self.derive(b"veytor-calendar-oauth.nonce")
    }

    fn derive(&self, label: &[u8]) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.expose().as_bytes());
        URL_SAFE_NO_PAD.encode(hmac::sign(&key, label).as_ref())
    }
}

/// Why a write of the connect flow did not happen.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("the session or the user is no longer live")]
    Unauthenticated,
    #[error("a calendar is already connected")]
    AlreadyConnected,
    #[error("the verifier could not be encrypted")]
    Encrypt(#[from] EncryptError),
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Where the browser goes, and the cookie it must bring back.
pub struct Authorization {
    pub url: Url,
    pub cookie: ConnectCookie,
}

/// Starts a connect, or a reconnect of a connection in `needs_reconnect`.
pub async fn authorize(
    pool: &PgPool,
    caller: &SessionPrincipal,
    provider: &dyn CalendarProvider,
    keys: &SecretKeys,
    redirect_uri: String,
    guard: Guard<'_>,
) -> Result<Authorization, ConnectError> {
    let mut tx = TenantTx::begin_guarded(pool, caller.scope(), guard.lock_timeout).await?;
    let now = live_caller(&mut tx, caller, guard)
        .await?
        .ok_or(ConnectError::Unauthenticated)?;
    let connection = repo::calendar_connections::standing(&mut tx, caller.user_id()).await?;
    if connection.as_ref().is_some_and(|c| !c.needs_reconnect) {
        return Err(ConnectError::AlreadyConnected);
    }

    let cookie = ConnectCookie::generate();
    let verifier = Secret::new(LinkToken::generate().expose().to_owned());
    let id = Uuid::new_v4();
    let code_verifier = keys.encrypt(verifier.expose().as_bytes(), &verifier_context(&tx, id))?;
    repo::calendar_connections::insert_request(
        &mut tx,
        &NewRequest {
            id,
            user_id: caller.user_id(),
            session_id: caller.session_id(),
            provider: provider.kind(),
            lookup_key: cookie.lookup_key(),
            code_verifier,
            connection_revision: connection.map(|c| c.revision),
            created_at: now,
            expires_at: now + REQUEST_LIFETIME,
        },
    )
    .await?;
    tx.commit().await?;

    let url = provider.authorization_url(&AuthorizationRequest {
        state: Secret::new(cookie.state()),
        nonce: Secret::new(cookie.nonce()),
        code_challenge: code_challenge(verifier.expose()),
        redirect_uri,
    });
    Ok(Authorization { url, cookie })
}

fn verifier_context(tx: &TenantTx, id: Uuid) -> SecretContext {
    SecretContext {
        organization_id: tx.organization_id(),
        table: "calendar_oauth_requests",
        column: "code_verifier",
        row_id: Some(id),
    }
}

/// The user and session rows `FOR SHARE`: the clock's reading when both are live, so that a
/// sign-out or a deactivation either committed before this or waits for this transaction.
async fn live_caller(
    tx: &mut TenantTx,
    caller: &SessionPrincipal,
    guard: Guard<'_>,
) -> Result<Option<Timestamp>, DbError> {
    let standing = repo::users::share_standing(tx, caller.user_id()).await?;
    let session = repo::sessions::share_times(tx, caller.session_id()).await?;
    let now = guard.clock.now();
    let active = standing.is_some_and(|s| s.status == Some(UserStatus::Active));
    let live = session.is_some_and(|s| s.user_id == caller.user_id() && !s.revoked_or_expired(now));
    Ok((active && live).then_some(now))
}
