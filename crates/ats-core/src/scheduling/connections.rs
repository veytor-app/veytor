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
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::auth::UserStatus;
use crate::auth::api_keys::Guard;
use crate::auth::link_token::LinkToken;
use crate::auth::sessions::SessionPrincipal;
use crate::db::DbError;
use crate::ids::{CalendarConnectionId, OrganizationId, UserId};
use crate::privacy::audit::{
    Actor, AuditEvent, CalendarDisconnectedBy, NewAuditEntry, Subject, TraceId,
};
use crate::repo;
use crate::repo::calendar_connections::{GrantRow, NewRequest, StoredConnection, StoredRequest};
use crate::scheduling::booking::jobs::CalendarSyncProducer;
use crate::scheduling::booking::sync;
use crate::scheduling::calendar::{
    AuthorizationRequest, CalendarError, CalendarProvider, CodeExchange, Credential, Grant,
    ProviderKind, ReconnectReason, code_challenge,
};
use crate::scheduling::lock::lock_interviewers;
use crate::secret::Secret;
use crate::secrets::{EncryptError, SecretContext, SecretKeys};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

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
    #[error("no encryption keys are configured")]
    NoKeys,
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

/// How a callback ended. Only `Connected` stored anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackResult {
    Connected,
    Denied,
    Expired,
    InvalidState,
    ScopeMissing,
    ExchangeFailed,
    AlreadyConnected,
}

impl CallbackResult {
    /// The `result` of the settings page's address.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Denied => "denied",
            Self::Expired => "expired",
            Self::InvalidState => "invalid_state",
            Self::ScopeMissing => "scope_missing",
            Self::ExchangeFailed => "exchange_failed",
            Self::AlreadyConnected => "already_connected",
        }
    }
}

/// What the provider's redirect carried.
pub struct Redirect {
    pub cookie: Option<String>,
    pub state: Option<String>,
    pub code: Option<Secret<String>>,
    /// The provider's error, when it answered with one instead of a code.
    pub error: Option<String>,
}

/// What the writes of the connect flow need.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub pool: &'a PgPool,
    pub providers: &'a CalendarProviders,
    /// `None` when `SECRETS_ENCRYPTION_KEYS` is not set: a connection can still be removed.
    pub keys: Option<&'a SecretKeys>,
    pub guard: Guard<'a>,
    pub trace_id: Option<&'a TraceId>,
}

/// Ends one authorization request: consumes it, exchanges the code outside any transaction, and
/// stores the grant while everything it rests on still holds (ADR 0023 A2).
pub async fn complete(
    context: Context<'_>,
    caller: &SessionPrincipal,
    redirect: Redirect,
    redirect_uri: String,
) -> Result<CallbackResult, ConnectError> {
    let Some(cookie) = redirect.cookie.as_deref().and_then(ConnectCookie::parse) else {
        return Ok(CallbackResult::InvalidState);
    };
    let state_matches = redirect
        .state
        .as_deref()
        .is_some_and(|state| state.as_bytes().ct_eq(cookie.state().as_bytes()).into());
    if !state_matches {
        return Ok(CallbackResult::InvalidState);
    }
    let keys = context.keys.ok_or(ConnectError::NoKeys)?;
    let request = match consume(context, caller, &cookie).await? {
        Ok(request) => request,
        Err(refused) => return Ok(refused),
    };
    if let Some(error) = redirect.error {
        // Only `access_denied` says that the user declined (RFC 6749 §4.1.2.1).
        return Ok(match error.as_str() {
            "access_denied" => CallbackResult::Denied,
            _ => CallbackResult::ExchangeFailed,
        });
    }
    let (Some(code), Some(provider)) = (redirect.code, context.providers.get(request.provider))
    else {
        return Ok(CallbackResult::ExchangeFailed);
    };
    let scope = caller.scope();
    let verifier_context = SecretContext {
        organization_id: scope.organization_id(),
        table: "calendar_oauth_requests",
        column: "code_verifier",
        row_id: Some(request.id),
    };
    let verifier = keys
        .decrypt(&request.code_verifier, &verifier_context)
        .ok()
        .and_then(|plain| String::from_utf8(plain.expose().to_vec()).ok());
    let Some(verifier) = verifier else {
        return Ok(CallbackResult::ExchangeFailed);
    };
    let exchange = CodeExchange {
        code,
        code_verifier: Secret::new(verifier),
        nonce: Secret::new(cookie.nonce()),
        redirect_uri,
        now: context.guard.clock.now(),
    };
    match provider.exchange_code(&exchange).await {
        Ok(grant) => store(context, keys, caller, &request, &grant).await,
        Err(CalendarError::Permanent {
            code: "scope_missing",
        }) => Ok(CallbackResult::ScopeMissing),
        Err(_) => Ok(CallbackResult::ExchangeFailed),
    }
}

/// Marks the request used, if this session started it and it is still good.
async fn consume(
    context: Context<'_>,
    caller: &SessionPrincipal,
    cookie: &ConnectCookie,
) -> Result<Result<StoredRequest, CallbackResult>, ConnectError> {
    let guard = context.guard;
    let mut tx = TenantTx::begin_guarded(context.pool, caller.scope(), guard.lock_timeout).await?;
    let request =
        repo::calendar_connections::lock_request(&mut tx, &cookie.lookup_key(), caller.user_id())
            .await?;
    let Some(request) = request else {
        return Ok(Err(CallbackResult::InvalidState));
    };
    if request.used || request.session_id != caller.session_id() {
        return Ok(Err(CallbackResult::InvalidState));
    }
    let now = guard.clock.now();
    if now >= request.expires_at {
        return Ok(Err(CallbackResult::Expired));
    }
    repo::calendar_connections::use_request(&mut tx, request.id, now).await?;
    tx.commit().await?;
    Ok(Ok(request))
}

/// The final store: one transaction, so that a sign-out, a deactivation or a disconnect during
/// the exchange wins.
async fn store(
    context: Context<'_>,
    keys: &SecretKeys,
    caller: &SessionPrincipal,
    request: &StoredRequest,
    grant: &Grant,
) -> Result<CallbackResult, ConnectError> {
    let guard = context.guard;
    let user_id = caller.user_id();
    // Built before the transaction: building takes a connection of the pool.
    let syncs = CalendarSyncProducer::build(context.pool.clone()).await?;
    let mut tx = TenantTx::begin_guarded(context.pool, caller.scope(), guard.lock_timeout).await?;
    if live_caller(&mut tx, caller, guard).await?.is_none() {
        return Ok(CallbackResult::Expired);
    }
    lock_interviewers(&mut tx, &[user_id]).await?;
    let existing = repo::calendar_connections::lock(&mut tx, user_id).await?;
    let unchanged = match (&existing, request.connection_revision) {
        (None, None) => true,
        (Some(row), Some(revision)) => row.needs_reconnect.is_some() && row.revision == revision,
        _ => false,
    };
    if !unchanged || !repo::calendar_connections::request_stands(&mut tx, request.id).await? {
        return Ok(CallbackResult::Expired);
    }
    let held = repo::calendar_connections::held_by_another(
        &mut tx,
        user_id,
        request.provider,
        &grant.provider_account_id,
    )
    .await?;
    if held {
        return Ok(CallbackResult::AlreadyConnected);
    }

    let now = guard.clock.now();
    let (same_account, replaced) = match existing {
        Some(row)
            if row.provider == request.provider
                && row.provider_account_id == grant.provider_account_id =>
        {
            (Some(row.id), None)
        }
        other => (None, other),
    };
    repo::calendar_connections::lock_grant_events(
        &mut tx,
        replaced.as_ref().map(|old| old.id),
        user_id,
        request.provider,
        &grant.provider_account_id,
    )
    .await?;
    let id = same_account.unwrap_or_else(CalendarConnectionId::new);
    let refresh_token = keys.encrypt(
        grant.refresh_token.expose().as_bytes(),
        &refresh_token_context(tx.organization_id(), id),
    )?;
    let row = GrantRow {
        account_email: grant.account_email.as_deref(),
        refresh_token: &refresh_token,
        granted_scopes: &grant.granted_scopes,
    };
    if let Some(old) = &replaced {
        repo::calendar_connections::delete(&mut tx, old.id).await?;
        audit(
            &mut tx,
            &context,
            Actor::User(user_id),
            user_id,
            AuditEvent::SchedulingCalendarDisconnected {
                connection_id: old.id,
                by: CalendarDisconnectedBy::Reconnect,
            },
        )
        .await?;
    }
    let stored = if same_account.is_some() {
        repo::calendar_connections::reconnect(&mut tx, id, &row, now).await?
    } else {
        repo::calendar_connections::insert(
            &mut tx,
            id,
            user_id,
            request.provider,
            &grant.provider_account_id,
            &row,
            now,
        )
        .await?
    };
    if !stored {
        return Ok(CallbackResult::AlreadyConnected);
    }
    audit(
        &mut tx,
        &context,
        Actor::User(user_id),
        user_id,
        AuditEvent::SchedulingCalendarConnected { connection_id: id },
    )
    .await?;
    sync::requeue_no_credential(
        &mut tx,
        &syncs,
        user_id,
        request.provider.as_str(),
        &grant.provider_account_id,
        now,
    )
    .await?;
    tx.commit().await?;
    if let Some(old) = replaced {
        revoke_token(context, caller.scope(), old).await;
    }
    Ok(CallbackResult::Connected)
}

async fn audit(
    tx: &mut TenantTx,
    context: &Context<'_>,
    actor: Actor,
    user_id: UserId,
    event: AuditEvent,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: None,
            actor,
            subject: Subject::User(user_id),
            event,
            trace_id: context.trace_id.cloned(),
            occurred_at: context.guard.clock.now(),
        },
    )
    .await?;
    Ok(())
}

/// What the stored refresh token is bound to.
fn refresh_token_context(
    organization_id: OrganizationId,
    id: CalendarConnectionId,
) -> SecretContext {
    SecretContext {
        organization_id,
        table: "calendar_connections",
        column: "refresh_token",
        row_id: Some(id.as_uuid()),
    }
}

/// Removes the caller's own connection.
pub async fn disconnect_own(
    context: Context<'_>,
    caller: &SessionPrincipal,
) -> Result<(), ConnectError> {
    let user = caller.user_id();
    disconnect(
        context,
        caller.scope(),
        user,
        Actor::User(user),
        CalendarDisconnectedBy::User,
    )
    .await
}

/// Removes a user's connection and ends their pending authorization requests in a transaction of
/// its own, then revokes the token at the provider.
pub async fn disconnect(
    context: Context<'_>,
    scope: &TenantScope,
    user_id: UserId,
    actor: Actor,
    by: CalendarDisconnectedBy,
) -> Result<(), ConnectError> {
    let mut tx = TenantTx::begin_guarded(context.pool, scope, context.guard.lock_timeout).await?;
    let removal = remove(&mut tx, context, user_id, actor, by).await?;
    tx.commit().await?;
    revoke(context, scope, removal).await;
    Ok(())
}

/// What [`remove`] took away. Its token is still valid at the provider until [`revoke`].
#[must_use = "revoke it after the commit"]
pub struct Removal(Option<StoredConnection>);

/// Removes a user's connection and ends their pending authorization requests in the caller's
/// transaction. Without a connection it only ends the requests. It takes the user's interviewer
/// lock, so a write of the `users` row comes before it, as in the final store (ADR 0023 A2).
pub async fn remove(
    tx: &mut TenantTx,
    context: Context<'_>,
    user_id: UserId,
    actor: Actor,
    by: CalendarDisconnectedBy,
) -> Result<Removal, DbError> {
    lock_interviewers(tx, &[user_id]).await?;
    repo::calendar_connections::delete_requests(tx, user_id).await?;
    let removed = repo::calendar_connections::lock(tx, user_id).await?;
    if let Some(row) = &removed {
        repo::calendar_connections::delete(tx, row.id).await?;
        let event = AuditEvent::SchedulingCalendarDisconnected {
            connection_id: row.id,
            by,
        };
        audit(tx, &context, actor, user_id, event).await?;
    }
    Ok(Removal(removed))
}

/// Revokes a removed connection's token at the provider. Call it after the commit.
pub async fn revoke(context: Context<'_>, scope: &TenantScope, removal: Removal) {
    if let Some(row) = removal.0 {
        revoke_token(context, scope, row).await;
    }
}

/// Best effort, after the commit that removed the row: a failure is logged, never returned, since
/// the removal stands.
async fn revoke_token(context: Context<'_>, scope: &TenantScope, removed: StoredConnection) {
    let Some(provider) = context.providers.get(removed.provider) else {
        return;
    };
    match account_in_use(context.pool, &removed).await {
        Ok(false) => {}
        Ok(true) => return,
        Err(error) => {
            tracing::warn!(connection_id = %removed.id, %error, "a calendar token was not revoked");
            return;
        }
    }
    let secret_context = refresh_token_context(scope.organization_id(), removed.id);
    let token = context.keys.and_then(|keys| {
        let plain = keys.decrypt(&removed.refresh_token, &secret_context).ok()?;
        String::from_utf8(plain.expose().to_vec()).ok()
    });
    let Some(token) = token else {
        tracing::warn!(connection_id = %removed.id, "a removed calendar token did not decrypt");
        return;
    };
    let credential = Credential::new(removed.id, removed.token_version, Secret::new(token));
    if let Err(error) = provider.revoke(&credential).await {
        tracing::warn!(connection_id = %removed.id, %error, "a calendar token was not revoked");
    }
}

async fn account_in_use(pool: &PgPool, removed: &StoredConnection) -> Result<bool, DbError> {
    let mut system = SystemTx::begin(pool).await?;
    let in_use = repo::calendar_connections::account_in_use(
        &mut system,
        removed.provider,
        &removed.provider_account_id,
    )
    .await?;
    system.commit().await?;
    Ok(in_use)
}

/// A connection's credential for one provider call, with what the writes after the call are
/// compared with.
pub struct Usable {
    pub user_id: UserId,
    pub provider: ProviderKind,
    pub revision: i64,
    pub credential: Credential,
}

/// The credential of a user's `active` connection.
pub async fn usable(
    tx: &mut TenantTx,
    keys: &SecretKeys,
    user_id: UserId,
) -> Result<Option<Usable>, DbError> {
    let Some(row) = repo::calendar_connections::get(tx, user_id).await? else {
        return Ok(None);
    };
    if row.needs_reconnect.is_some() {
        return Ok(None);
    }
    let token = keys
        .decrypt(
            &row.refresh_token,
            &refresh_token_context(tx.organization_id(), row.id),
        )
        .ok()
        .and_then(|plain| String::from_utf8(plain.expose().to_vec()).ok());
    let Some(token) = token else {
        tracing::error!(connection_id = %row.id, "a stored calendar token did not decrypt");
        return Ok(None);
    };
    Ok(Some(Usable {
        user_id,
        provider: row.provider,
        revision: row.revision,
        credential: Credential::new(row.id, row.token_version, Secret::new(token)),
    }))
}

/// What a provider call leaves behind (spec §7.2): a rotated token is stored, and a refused one
/// sets `needs_reconnect`. Both only while the row still holds the token that was used, so a
/// late answer never undoes a reconnect. Call it after **every** call, outside any transaction.
pub async fn record_call(
    context: Context<'_>,
    scope: &TenantScope,
    used: &Usable,
    error: Option<CalendarError>,
) -> Result<(), ConnectError> {
    let rotated = used.credential.take_rotated_token();
    let reason: Option<ReconnectReason> = match error {
        Some(CalendarError::NeedsReconnect { reason }) => Some(reason),
        _ => None,
    };
    if rotated.is_none() && reason.is_none() {
        return Ok(());
    }
    let mut tx = TenantTx::begin_guarded(context.pool, scope, context.guard.lock_timeout).await?;
    lock_interviewers(&mut tx, &[used.user_id]).await?;
    let id = used.credential.connection_id;
    let mut token_version = used.credential.token_version;
    let now = context.guard.clock.now();
    if let Some(rotated) = rotated {
        let keys = context.keys.ok_or(ConnectError::NoKeys)?;
        let sealed = keys.encrypt(
            rotated.expose().as_bytes(),
            &refresh_token_context(tx.organization_id(), id),
        )?;
        let stored = repo::calendar_connections::rotate_token(
            &mut tx,
            id,
            used.revision,
            token_version,
            &sealed,
            now,
        )
        .await?;
        if !stored {
            // Another call replaced the token that was used, so a refusal says nothing about
            // the one in the row.
            return Ok(());
        }
        token_version += 1;
    }
    if let Some(reason) = reason {
        let marked = repo::calendar_connections::set_needs_reconnect(
            &mut tx,
            id,
            used.revision,
            token_version,
            reason,
            now,
        )
        .await?;
        if marked {
            let event = AuditEvent::SchedulingCalendarNeedsReconnect {
                connection_id: id,
                reason,
            };
            audit(&mut tx, &context, Actor::System, used.user_id, event).await?;
        }
    }
    tx.commit().await?;
    Ok(())
}
