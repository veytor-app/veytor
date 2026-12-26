//! MCP keys (MCP spec §5.1, §6.1, §7.3; ADR 0020 B1).
//!
//! An MCP key is an API key of `kind = 'mcp'` that acts as its user on `/mcp` and nowhere else.
//! It shares the format, the secret hash, and the `key_id` namespace of
//! [`crate::auth::api_keys`].
//!
//! Every write runs in one guarded transaction that takes, in this order, the exclusive
//! authorization lock of the key's user ([`repo::authorization::lock_user`]), the organization
//! row (not on a user's own revocation), for a revocation the key's row, and the caller's
//! `users` and `sessions` rows `FOR SHARE`. It reads the clock after the last lock and decides on
//! those rows. A password change, a reset, and a deactivation take the same authorization lock
//! first and revoke the user's keys ([`revoke_all_for_user`]), so a key issued concurrently is
//! either revoked by them or refused here.

use std::time::Duration;

use jiff::Timestamp;
use sqlx::{PgPool, Row};

use crate::ai::clock;
use crate::auth::api_keys::{self, ApiKeyToken, Guard, KeyWriteError, secret_matches};
use crate::auth::permissions::{BusinessUnitFilter, OrgPermission, Permissions};
use crate::auth::sessions::SessionPrincipal;
use crate::auth::{OrgRole, UserStatus};
use crate::db::DbError;
use crate::gate_proposals;
use crate::ids::{ApiKeyId, OrganizationId, UserId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::repo;
use crate::repo::mcp_keys::McpKey;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// The most keys a user may have that are neither revoked nor expired.
pub const MAX_LIVE_KEYS: i64 = 5;
/// The longest a key may live.
pub const MAX_LIFETIME: Duration = Duration::from_secs(90 * 24 * 60 * 60);

/// The latest expiry a key created at `now` may have.
pub fn latest_expiry(now: Timestamp) -> Timestamp {
    clock::add(now, MAX_LIFETIME)
}

/// An authenticated MCP key: the user it acts as, with the role read for this request.
#[derive(Clone, PartialEq, Eq)]
pub struct McpKeyPrincipal {
    pub scope: TenantScope,
    pub api_key_id: ApiKeyId,
    pub user_id: UserId,
    pub org_role: OrgRole,
    /// `tlv_<key_id>`: identifies the key in logs and cannot authenticate.
    pub display_prefix: String,
}

impl std::fmt::Debug for McpKeyPrincipal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpKeyPrincipal")
            .field("api_key_id", &self.api_key_id)
            .field("user_id", &self.user_id)
            .finish_non_exhaustive()
    }
}

impl McpKeyPrincipal {
    pub fn organization_id(&self) -> OrganizationId {
        self.scope.organization_id()
    }
}

const FIND: &str = "\
SELECT k.id, k.organization_id, k.secret_hash, k.user_id, u.status, u.org_role,
       (extract(epoch FROM k.expires_at) * 1000000)::bigint AS expires_at,
       k.revoked_at IS NOT NULL AS revoked
FROM api_keys k
JOIN users u ON u.organization_id = k.organization_id AND u.id = k.user_id
WHERE k.key_id = $1 AND k.kind = 'mcp'";

/// System scope: the principal of `presented`, if it is an MCP key whose secret matches, that is
/// neither revoked nor expired at `now`, and whose user is active. It writes nothing.
pub async fn resolve(
    pool: &PgPool,
    presented: &str,
    now: Timestamp,
) -> Result<Option<McpKeyPrincipal>, DbError> {
    let Some(token) = ApiKeyToken::parse(presented) else {
        return Ok(None);
    };
    let mut tx = SystemTx::begin(pool).await?;
    let row = sqlx::query(FIND)
        .bind(token.key_id())
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let stored: Vec<u8> = row.try_get("secret_hash")?;
    let revoked: bool = row.try_get("revoked")?;
    let expires_at: i64 = row.try_get("expires_at")?;
    let status: String = row.try_get("status")?;
    if revoked
        || now >= repo::from_micros(expires_at)
        || !secret_matches(&stored, &token.secret_hash())
        || UserStatus::parse(&status) != Some(UserStatus::Active)
    {
        return Ok(None);
    }
    let role: String = row.try_get("org_role")?;
    let Some(org_role) = OrgRole::parse(&role) else {
        return Ok(None);
    };
    Ok(Some(McpKeyPrincipal {
        scope: TenantScope::new(OrganizationId::from_uuid(row.try_get("organization_id")?)),
        api_key_id: ApiKeyId::from_uuid(row.try_get("id")?),
        user_id: UserId::from_uuid(row.try_get("user_id")?),
        org_role,
        display_prefix: token.display_prefix(),
    }))
}

/// Records a use of the accepted `key`, at most once per minute, as for an organization key.
pub async fn record_use(
    pool: &PgPool,
    key: &McpKeyPrincipal,
    now: Timestamp,
) -> Result<(), DbError> {
    api_keys::touch(pool, &key.scope, key.api_key_id, now).await
}

/// Why a key write or read was refused. Nothing was stored or revoked.
#[derive(Debug, thiserror::Error)]
pub enum McpKeyError {
    /// The caller's session ended, or the caller is no longer an active user: `401`.
    #[error("the caller is no longer authenticated")]
    Unauthenticated,
    /// The password changed since the request verified it: `401 invalid-credentials`.
    #[error("the password changed")]
    PasswordChanged,
    /// The caller does not hold the permission: `403 forbidden`.
    #[error("the caller may not manage MCP keys")]
    Forbidden,
    /// No such key for this caller: `404 not-found`.
    #[error("not found")]
    NotFound,
    /// The user already has [`MAX_LIVE_KEYS`] live keys: `409 conflict`.
    #[error("too many live keys")]
    Limit,
    /// The expiry is not after the decision time: `422`.
    #[error("the expiry has passed")]
    ExpiryPassed,
    /// The expiry is more than [`MAX_LIFETIME`] after the decision time: `422`.
    #[error("the expiry is too far ahead")]
    ExpiryTooFar,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<sqlx::Error> for McpKeyError {
    fn from(err: sqlx::Error) -> Self {
        Self::Db(err.into())
    }
}

impl From<KeyWriteError> for McpKeyError {
    fn from(err: KeyWriteError) -> Self {
        match err {
            KeyWriteError::Unauthenticated => Self::Unauthenticated,
            KeyWriteError::NotFound => Self::NotFound,
            KeyWriteError::Db(err) => Self::Db(err),
            _ => Self::Forbidden,
        }
    }
}

/// Whether the user holds `mcp_keys.manage_own` on the rows of `tx`: an owner, an admin, or a
/// member who is a recruiter or a hiring manager in at least one unit that is not archived.
pub async fn may_manage_own(
    tx: &mut TenantTx,
    user_id: UserId,
    org_role: OrgRole,
) -> Result<bool, DbError> {
    let mut memberships = repo::memberships::for_user(tx, user_id).await?;
    if org_role == OrgRole::Member && !memberships.is_empty() {
        // One read however long the list is: this runs under the organization lock too.
        let held = BusinessUnitFilter::Only(memberships.keys().copied().collect());
        let active: std::collections::BTreeSet<_> = repo::business_units::list(tx, &held, false)
            .await?
            .into_iter()
            .map(|unit| unit.id)
            .collect();
        memberships.retain(|unit, _| active.contains(unit));
    }
    Ok(Permissions::for_user(org_role, &memberships).has(OrgPermission::McpKeysManageOwn))
}

/// Re-reads the caller under `FOR SHARE` locks and the clock, then requires a live session, an
/// active user, and `mcp_keys.manage_own`. Returns the decision time.
async fn recheck_owner(
    tx: &mut TenantTx,
    caller: &SessionPrincipal,
    guard: Guard<'_>,
) -> Result<Timestamp, McpKeyError> {
    let standing = repo::users::share_standing(tx, caller.user_id()).await?;
    let session = repo::sessions::share_times(tx, caller.session_id()).await?;
    let now = guard.clock.now();
    let standing = standing
        .filter(|standing| standing.status == Some(UserStatus::Active))
        .ok_or(McpKeyError::Unauthenticated)?;
    if !session.is_some_and(|session| {
        session.user_id == caller.user_id() && !session.revoked_or_expired(now)
    }) {
        return Err(McpKeyError::Unauthenticated);
    }
    let role = standing.org_role.ok_or(McpKeyError::Unauthenticated)?;
    if !may_manage_own(tx, caller.user_id(), role).await? {
        return Err(McpKeyError::Forbidden);
    }
    Ok(now)
}

/// A key to create for the caller.
#[derive(Debug, Clone)]
pub struct IssueRequest<'a> {
    /// Already trimmed and validated.
    pub name: &'a str,
    pub expires_at: Timestamp,
    /// The password hash the request verified `current_password` against.
    pub verified_hash: &'a str,
    pub trace_id: Option<TraceId>,
}

/// A created key and the full key, shown this once.
#[derive(Debug)]
pub struct Issued {
    pub key: McpKey,
    pub token: ApiKeyToken,
}

/// Why [`issue`] created no key, and how far it got with the caller's password.
#[derive(Debug)]
pub enum IssueError {
    /// It ended before it compared the verified hash with the stored one, so nothing shows that
    /// the password was still the caller's.
    BeforeComparison(McpKeyError),
    /// The stored hash is no longer the verified one.
    PasswordChanged,
    /// The hashes matched, and the write ended afterwards.
    AfterMatch(McpKeyError),
}

/// Creates a key for `caller`, who just proved their password.
pub async fn issue(
    pool: &PgPool,
    caller: &SessionPrincipal,
    request: IssueRequest<'_>,
    guard: Guard<'_>,
) -> Result<Issued, IssueError> {
    let (mut tx, now, stored) = read_for_issue(pool, caller, guard)
        .await
        .map_err(IssueError::BeforeComparison)?;
    if stored.as_deref() != Some(request.verified_hash) {
        return Err(IssueError::PasswordChanged);
    }
    let issued = write_key(&mut tx, caller.user_id(), request, now)
        .await
        .map_err(IssueError::AfterMatch)?;
    tx.commit()
        .await
        .map_err(|error| IssueError::AfterMatch(error.into()))?;
    Ok(issued)
}

/// Locks and rechecks the caller, and reads the password hash they hold now.
async fn read_for_issue(
    pool: &PgPool,
    caller: &SessionPrincipal,
    guard: Guard<'_>,
) -> Result<(TenantTx, Timestamp, Option<String>), McpKeyError> {
    let user_id = caller.user_id();
    let mut tx = TenantTx::begin_guarded(pool, caller.scope(), guard.lock_timeout).await?;
    repo::authorization::lock_user(&mut tx, user_id).await?;
    repo::organizations::lock(&mut tx).await?;
    let now = recheck_owner(&mut tx, caller, guard).await?;
    let stored = repo::users::password_hash(&mut tx, user_id).await?;
    Ok((tx, now, stored.flatten()))
}

/// Inserts the key and its audit row, within the limits. The caller commits.
async fn write_key(
    tx: &mut TenantTx,
    user_id: UserId,
    request: IssueRequest<'_>,
    now: Timestamp,
) -> Result<Issued, McpKeyError> {
    if request.expires_at <= now {
        return Err(McpKeyError::ExpiryPassed);
    }
    if request.expires_at > latest_expiry(now) {
        return Err(McpKeyError::ExpiryTooFar);
    }
    if repo::mcp_keys::count_live(tx, user_id, now).await? >= MAX_LIVE_KEYS {
        return Err(McpKeyError::Limit);
    }
    let token = ApiKeyToken::generate();
    let id = ApiKeyId::new();
    repo::mcp_keys::create(
        tx,
        id,
        &token,
        request.name,
        user_id,
        now,
        request.expires_at,
    )
    .await?;
    let key = repo::mcp_keys::get(tx, id)
        .await?
        .ok_or(McpKeyError::NotFound)?;
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: None,
            actor: Actor::User(user_id),
            subject: Subject::User(user_id),
            event: AuditEvent::McpKeyCreated { api_key_id: id },
            trace_id: request.trace_id,
            occurred_at: now,
        },
    )
    .await?;
    Ok(Issued { key, token })
}

/// Revokes one of the caller's own keys. Idempotent; another user's key is `NotFound`.
pub async fn revoke_own(
    pool: &PgPool,
    caller: &SessionPrincipal,
    id: ApiKeyId,
    trace_id: Option<TraceId>,
    guard: Guard<'_>,
) -> Result<(), McpKeyError> {
    let user_id = caller.user_id();
    let mut tx = TenantTx::begin_guarded(pool, caller.scope(), guard.lock_timeout).await?;
    repo::authorization::lock_user(&mut tx, user_id).await?;
    let target = repo::mcp_keys::lock(&mut tx, id).await?;
    let now = recheck_owner(&mut tx, caller, guard).await?;
    let target = target
        .filter(|key| key.user_id == user_id)
        .ok_or(McpKeyError::NotFound)?;
    if repo::mcp_keys::revoke(&mut tx, id, now).await? {
        gate_proposals::cancel_for_key(&mut tx, id, now).await?;
        audit_revocation(&mut tx, target.user_id, id, user_id, trace_id, now).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Revokes any key of the organization, for a holder of `api_keys.manage`. Idempotent.
pub async fn revoke_any(
    pool: &PgPool,
    caller: &SessionPrincipal,
    id: ApiKeyId,
    trace_id: Option<TraceId>,
    guard: Guard<'_>,
) -> Result<(), McpKeyError> {
    let mut tx = TenantTx::begin_guarded(pool, caller.scope(), guard.lock_timeout).await?;
    // Which user's lock comes first. A key never changes its user.
    let owner = repo::mcp_keys::get(&mut tx, id)
        .await?
        .map(|key| key.user_id);
    if let Some(owner) = owner {
        repo::authorization::lock_user(&mut tx, owner).await?;
    }
    repo::organizations::lock(&mut tx).await?;
    let target = repo::mcp_keys::lock(&mut tx, id).await?;
    let now = api_keys::recheck_caller(&mut tx, caller, guard.clock).await?;
    let target = target.ok_or(McpKeyError::NotFound)?;
    if repo::mcp_keys::revoke(&mut tx, id, now).await? {
        gate_proposals::cancel_for_key(&mut tx, id, now).await?;
        audit_revocation(&mut tx, target.user_id, id, caller.user_id(), trace_id, now).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// The `mcp_key.revoked` row of one key of `user_id`, revoked by `by`.
async fn audit_revocation(
    tx: &mut TenantTx,
    user_id: UserId,
    api_key_id: ApiKeyId,
    by: UserId,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<(), DbError> {
    append_revocation(
        tx,
        Actor::User(by),
        user_id,
        api_key_id,
        (by != user_id).then_some(by),
        trace_id,
        now,
    )
    .await
}

async fn append_revocation(
    tx: &mut TenantTx,
    actor: Actor,
    user_id: UserId,
    api_key_id: ApiKeyId,
    revoked_by: Option<UserId>,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: None,
            actor,
            subject: Subject::User(user_id),
            event: AuditEvent::McpKeyRevoked {
                api_key_id,
                revoked_by,
            },
            trace_id,
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}

/// Revokes every unrevoked MCP key of `user_id` in the caller's transaction, which already holds
/// the user's exclusive authorization lock, and records each revocation. A password change, a
/// reset, and a deactivation call it before they write the `users` row.
pub async fn revoke_all_for_user(
    tx: &mut TenantTx,
    user_id: UserId,
    actor: Actor,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<(), DbError> {
    let revoked_by = match actor {
        Actor::User(by) if by != user_id => Some(by),
        _ => None,
    };
    for api_key_id in repo::mcp_keys::revoke_all_for_user(tx, user_id, now).await? {
        append_revocation(
            tx,
            actor,
            user_id,
            api_key_id,
            revoked_by,
            trace_id.clone(),
            now,
        )
        .await?;
    }
    Ok(())
}
