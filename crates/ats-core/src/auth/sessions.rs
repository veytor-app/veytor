//! Server-side sessions (spec §7.3, ADR 0003 §3).
//!
//! A session token is 32 bytes from the operating system's random source, sent to the browser
//! base64url-encoded (no padding) in the `__Host-talvoro_session` cookie. The `sessions` table
//! stores only the token's SHA-256, looked up by indexed equality. [`resolve`] is the
//! system-scope lookup of ADR 0003 §1: it runs before the tenant is known, writes nothing,
//! checks the user is still active and the session has neither been revoked nor expired, and
//! hands out the [`TenantScope`] that opens tenant transactions. [`extend_guarded`] then
//! writes accepted activity in its own guarded transaction.

use std::fmt;
use std::time::Duration;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};

use crate::ai::{Clock, clock};
use crate::auth::{OrgRole, SessionSettings, UserStatus};
use crate::db::DbError;
use crate::ids::{OrganizationId, SessionId, UserId};
use crate::repo::{self, from_micros, micros};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// The length of a session token, in bytes.
pub const TOKEN_BYTES: usize = 32;

/// A session token. `Debug` and `Display` never show it.
#[derive(Clone, PartialEq, Eq)]
pub struct SessionToken {
    bytes: [u8; TOKEN_BYTES],
    encoded: String,
}

impl SessionToken {
    /// A new token from the operating system's random source.
    pub fn generate() -> Self {
        let mut bytes = [0u8; TOKEN_BYTES];
        OsRng.fill_bytes(&mut bytes);
        Self {
            bytes,
            encoded: URL_SAFE_NO_PAD.encode(bytes),
        }
    }

    /// Parses a cookie value. Anything but 32 base64url bytes is `None`.
    pub fn from_cookie_value(value: &str) -> Option<Self> {
        let decoded = URL_SAFE_NO_PAD.decode(value).ok()?;
        let bytes: [u8; TOKEN_BYTES] = decoded.try_into().ok()?;
        Some(Self {
            bytes,
            encoded: value.to_owned(),
        })
    }

    /// The cookie value. Send it to the browser only.
    pub fn cookie_value(&self) -> &str {
        &self.encoded
    }

    /// The SHA-256 the server stores.
    pub fn hash(&self) -> [u8; 32] {
        Sha256::digest(self.bytes).into()
    }
}

impl fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionToken([REDACTED])")
    }
}

/// An authenticated cookie session. Only the credential checks in this module and its
/// siblings can construct one.
///
/// ```compile_fail
/// use ats_core::{auth::sessions::SessionPrincipal, ids::UserId};
/// fn forge(mut session: SessionPrincipal, user: UserId) {
///     session.user_id = user;
/// }
/// ```
/// ```compile_fail
/// use ats_core::{auth::sessions::SessionPrincipal, ids::UserId};
/// fn forge(session: SessionPrincipal, user: UserId) -> SessionPrincipal {
///     SessionPrincipal { user_id: user, ..session }
/// }
/// ```
/// ```compile_fail
/// use ats_core::auth::sessions::SessionPrincipal;
/// fn forge(session: SessionPrincipal) -> SessionPrincipal {
///     SessionPrincipal {
///         scope: *session.scope(), session_id: session.session_id(),
///         user_id: session.user_id(), org_role: session.org_role(),
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPrincipal {
    scope: TenantScope,
    session_id: SessionId,
    user_id: UserId,
    org_role: OrgRole,
}

impl SessionPrincipal {
    pub(in crate::auth) fn new(
        scope: TenantScope,
        session_id: SessionId,
        user_id: UserId,
        org_role: OrgRole,
    ) -> Self {
        Self {
            scope,
            session_id,
            user_id,
            org_role,
        }
    }

    pub fn organization_id(&self) -> OrganizationId {
        self.scope.organization_id()
    }

    pub fn scope(&self) -> &TenantScope {
        &self.scope
    }
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }
    pub fn user_id(&self) -> UserId {
        self.user_id
    }
    pub fn org_role(&self) -> OrgRole {
        self.org_role
    }
}

/// Proof of a staff member's authenticated cookie session. A key cannot stand in for its
/// creator, and readers must resolve the staff member's current unit permissions themselves.
///
/// ```compile_fail
/// use ats_core::{auth::sessions::StaffPrincipal, ids::UserId};
/// fn forge(mut principal: StaffPrincipal, user: UserId) {
///     principal.user_id = user;
/// }
/// ```
/// ```compile_fail
/// use ats_core::{auth::sessions::StaffPrincipal, ids::UserId};
/// fn forge(principal: StaffPrincipal, user: UserId) -> StaffPrincipal {
///     StaffPrincipal { user_id: user, ..principal }
/// }
/// ```
/// ```compile_fail
/// use ats_core::auth::sessions::StaffPrincipal;
/// fn forge(principal: StaffPrincipal) -> StaffPrincipal {
///     StaffPrincipal {
///         organization_id: principal.organization_id(), session_id: principal.session_id(),
///         user_id: principal.user_id(),
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaffPrincipal {
    organization_id: OrganizationId,
    session_id: SessionId,
    user_id: UserId,
}

impl StaffPrincipal {
    pub(in crate::auth) fn new(session: &SessionPrincipal) -> Self {
        Self {
            organization_id: session.organization_id(),
            session_id: session.session_id(),
            user_id: session.user_id(),
        }
    }

    pub fn organization_id(&self) -> OrganizationId {
        self.organization_id
    }
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }
    pub fn user_id(&self) -> UserId {
        self.user_id
    }
}

/// The expiries of a session created or extended at `now`.
pub(crate) fn expiries(
    created_at: Timestamp,
    now: Timestamp,
    settings: &SessionSettings,
) -> (Timestamp, Timestamp) {
    let absolute = clock::add(created_at, settings.absolute_timeout);
    let idle = clock::add(now, settings.idle_timeout).min(absolute);
    (idle, absolute)
}

/// Store a normal session and record the sign-in after the caller locks the active user.
pub(crate) async fn issue(
    tx: &mut TenantTx,
    user_id: UserId,
    now: Timestamp,
    settings: &SessionSettings,
    new_password_hash: Option<&str>,
) -> Result<(SessionToken, SessionId), DbError> {
    let token = SessionToken::generate();
    let (idle_expires_at, absolute_expires_at) = expiries(now, now, settings);
    let id = SessionId::new();
    repo::sessions::create(
        tx,
        &repo::sessions::NewSession {
            id,
            user_id,
            token_hash: token.hash(),
            created_at: now,
            idle_expires_at,
            absolute_expires_at,
        },
    )
    .await?;
    repo::users::record_sign_in(tx, user_id, now, new_password_hash).await?;
    Ok((token, id))
}

const FIND: &str = "\
SELECT s.id, s.organization_id, s.user_id,
       (extract(epoch FROM s.created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM s.last_seen_at) * 1000000)::bigint AS last_seen_at,
       (extract(epoch FROM s.idle_expires_at) * 1000000)::bigint AS idle_expires_at,
       (extract(epoch FROM s.absolute_expires_at) * 1000000)::bigint AS absolute_expires_at,
       (extract(epoch FROM s.revoked_at) * 1000000)::bigint AS revoked_at,
       u.org_role, u.status
FROM sessions s
JOIN users u ON u.organization_id = s.organization_id AND u.id = s.user_id
WHERE s.token_hash = $1";

const PURGE: &str = "\
DELETE FROM sessions s
USING (
    SELECT id FROM sessions
    WHERE revoked_at IS NOT NULL
       OR idle_expires_at <= to_timestamp($1::float8 / 1000000)
    FOR UPDATE SKIP LOCKED
) locked
WHERE s.id = locked.id";

/// System scope: the session of `token`, if it exists, has not been revoked, has not expired
/// at `now`, and belongs to an active user, with no side effect: a revoked or expired session
/// is not deleted and the idle expiry is not extended (spec §7.1 order of checks, step 1). The
/// lookup takes no row lock, so a row another transaction holds never delays the rejection
/// (ADR 0003 §2, ADR 0014 A1).
///
/// For operations with a final credential check under a lock (the key operations of spec §7.7):
/// they resolve the session with this, re-check it on its locked row, and write the extension
/// with [`extend_guarded`] only after that check accepted it, so a request that answers `401`
/// there leaves the session's `last_seen_at` and idle expiry as they were.
pub async fn resolve(
    pool: &PgPool,
    token: &SessionToken,
    now: Timestamp,
) -> Result<Option<(SessionPrincipal, Option<StaffPrincipal>)>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let row = sqlx::query(FIND)
        .bind(&token.hash()[..])
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let idle_expires_at = from_micros(row.try_get("idle_expires_at")?);
    let absolute_expires_at = from_micros(row.try_get("absolute_expires_at")?);
    let revoked_at: Option<i64> = row.try_get("revoked_at")?;
    if repo::sessions::revoked_or_expired(
        revoked_at.map(from_micros),
        idle_expires_at,
        absolute_expires_at,
        now,
    ) {
        return Ok(None);
    }
    let role: String = row.try_get("org_role")?;
    let status: String = row.try_get("status")?;
    let (Some(org_role), Some(UserStatus::Active)) =
        (OrgRole::parse(&role), UserStatus::parse(&status))
    else {
        return Ok(None);
    };
    let session = SessionPrincipal::new(
        TenantScope::new(OrganizationId::from_uuid(row.try_get("organization_id")?)),
        SessionId::from_uuid(row.try_get("id")?),
        UserId::from_uuid(row.try_get("user_id")?),
        org_role,
    );
    let staff = StaffPrincipal::new(&session);
    Ok(Some((session, Some(staff))))
}

/// Whether [`extend_guarded`] wrote the extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extension {
    Extended,
    /// The session is gone, was revoked, or its idle or absolute expiry has passed on the
    /// clock reading taken after its row was locked.
    Expired,
    /// The last extension is less than [`SessionSettings::EXTEND_INTERVAL`] old.
    NotDue,
}

/// The deferred session activity write (spec §7.1 order of checks, step 4; ADR 0007 §1).
///
/// A short guarded transaction of its own, with no organization lock: it locks the session row,
/// reads `clock` after that lock, writes nothing when the session is missing or has passed its
/// idle or absolute expiry on that reading, and moves `last_seen_at` and the idle expiry only
/// forward and only when the extension is due. A delayed write never restores a session past
/// its deadline, and writes that arrive out of order never move the times back.
pub async fn extend_guarded(
    pool: &PgPool,
    session: &SessionPrincipal,
    clock: &dyn Clock,
    settings: &SessionSettings,
    lock_timeout: Duration,
) -> Result<Extension, DbError> {
    let mut tx = TenantTx::begin_guarded(pool, &session.scope, lock_timeout).await?;
    let times = repo::sessions::lock_times(&mut tx, session.session_id).await?;
    let now = clock.now();
    let Some(times) = times else {
        return Ok(Extension::Expired);
    };
    if times.revoked_or_expired(now) {
        return Ok(Extension::Expired);
    }
    if now <= times.last_seen_at
        || clock::until(times.last_seen_at, now) < SessionSettings::EXTEND_INTERVAL
    {
        return Ok(Extension::NotDue);
    }
    let (idle, _) = expiries(times.created_at, now, settings);
    repo::sessions::extend_forward(&mut tx, session.session_id, now, idle).await?;
    tx.commit().await?;
    Ok(Extension::Extended)
}

/// System scope: deletes every revoked session and every session whose idle (and therefore
/// absolute) expiry has passed at `now`, skipping rows it cannot lock at once
/// `FOR UPDATE SKIP LOCKED`.
pub async fn purge_expired(pool: &PgPool, now: Timestamp) -> Result<u64, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let deleted = sqlx::query(PURGE)
        .bind(micros(now))
        .execute(tx.conn())
        .await?
        .rows_affected();
    tx.commit().await?;
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn tokens_are_32_random_bytes_and_round_trip_through_the_cookie() {
        let token = SessionToken::generate();
        assert_eq!(token.cookie_value().len(), 43);
        let parsed = SessionToken::from_cookie_value(token.cookie_value()).unwrap();
        assert_eq!(parsed.hash(), token.hash());
        assert_ne!(SessionToken::generate().hash(), token.hash());
        assert_eq!(format!("{token:?}"), "SessionToken([REDACTED])");
        for bad in ["", "abc", "!!!!", &"A".repeat(44)] {
            assert!(SessionToken::from_cookie_value(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_idle_expiry_never_passes_the_absolute_expiry() {
        let created: Timestamp = "2026-11-30T00:00:00Z".parse().unwrap();
        let settings = SessionSettings::default();
        let (idle, absolute) = expiries(created, created, &settings);
        assert_eq!(idle, clock::add(created, Duration::from_secs(12 * 3600)));
        assert_eq!(
            absolute,
            clock::add(created, Duration::from_secs(7 * 86400))
        );
        let late = clock::add(created, Duration::from_secs(7 * 86400 - 60));
        assert_eq!(expiries(created, late, &settings).0, absolute);
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_stored_hash_is_fixed() {
        let token =
            SessionToken::from_cookie_value("AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM").unwrap();
        assert_eq!(
            hex::encode(token.hash()),
            "648aa5c579fb30f38af744d97d6ec840c7a91277a499a0d780f3e7314eca090b"
        );
    }
}
