//! Password reset by email (spec §7.4, ADR 0003 §1-§3).
//!
//! - **Request.** [`ResetThrottle::take_ip`] allows at most [`IP_LIMIT`] requests per client IP
//!   per one-hour UTC window; beyond that the request is `429`. [`prepare`] then looks the
//!   account up by organization slug and email in system scope. Only an active user gets a link,
//!   at most [`ADDRESS_LIMIT`] per (slug, email) per window: it stores the SHA-256 of a new token
//!   (deleting the user's unused ones, so only the newest link works) and returns what the email
//!   needs. Unknown slugs, unknown emails, deactivated users, and addresses over their limit all
//!   return `None`, and the caller answers every case the same way.
//! - **Confirm.** [`confirm`] finds the token in system scope, checks the new password, and in
//!   the user's tenant transaction marks the token used, deletes the user's other unused
//!   tokens, stores the new hash, and ends every session of the user. The user is not signed in.
//!   A signed-in password change deletes the user's unused tokens too.
//!
//! Counters live in `password_reset_windows`, keyed by SHA-256 hashes with a domain prefix,
//! never the slug, email, or address in clear.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::ai::clock;
use crate::auth::UserStatus;
use crate::auth::link_token::LinkToken;
use crate::auth::mcp_keys;
use crate::auth::password::PasswordHasher;
use crate::auth::throttle::ip_key;
use crate::auth::validate::{self, Invalid, normalize_email, normalize_slug};
use crate::db::DbError;
use crate::gate_proposals;
use crate::ids::{OrganizationId, UserId};
use crate::privacy::audit::Actor;
use crate::repo;
use crate::repo::micros;
use crate::secret::Secret;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// How long a reset link works (spec §5.6).
pub const VALIDITY: Duration = Duration::from_secs(60 * 60);
/// The length of a throttling window.
pub const WINDOW: Duration = Duration::from_secs(60 * 60);
/// Reset requests per client IP per window; beyond it, `429`.
pub const IP_LIMIT: i32 = 20;
/// Reset emails per (organization slug, email) per window; beyond it, nothing is sent.
pub const ADDRESS_LIMIT: i32 = 3;

/// The path of the page that sets the new password. The token goes in the fragment.
pub const RESET_PATH: &str = "/auth/reset-password";

/// The start of the one-hour window that contains `now`.
pub fn window_start(now: Timestamp) -> Timestamp {
    let secs = now.as_second();
    let window = WINDOW.as_secs() as i64;
    Timestamp::from_second(secs - secs.rem_euclid(window)).expect("in range")
}

/// The counter key of a client IP. Separate from the login throttle's key for the same address.
pub fn ip_counter_key(ip: IpAddr) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"talvoro.password-reset.ip.v1\0");
    hasher.update(ip_key(ip));
    hasher.finalize().into()
}

/// The counter key of a normalized (slug, email) pair: SHA-256 over a domain prefix and both
/// values, each length-prefixed so that no two pairs share an input.
pub fn address_counter_key(normalized_slug: &str, normalized_email: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"talvoro.password-reset.address.v1\0");
    for part in [normalized_slug, normalized_email] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.finalize().into()
}

const TAKE: &str = "\
INSERT INTO password_reset_windows AS w (key_hash, window_start, count)
SELECT $1, to_timestamp($2), $4 WHERE $4 <= $3
ON CONFLICT (key_hash, window_start) DO UPDATE
    SET count = w.count + $4
    WHERE w.count + $4 <= $3
RETURNING w.count";

const PURGE: &str = "DELETE FROM password_reset_windows WHERE window_start < to_timestamp($1)";

/// The reset counters in PostgreSQL, shared by every API process. The table holds no tenant
/// data, so it needs no tenant scope.
#[derive(Debug, Clone)]
pub struct ResetThrottle {
    pool: PgPool,
}

impl ResetThrottle {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Counts one request from `ip` in the window of `now`, or returns how long until the
    /// window ends when the IP has used its [`IP_LIMIT`].
    pub async fn take_ip(
        &self,
        ip: IpAddr,
        now: Timestamp,
    ) -> Result<Result<(), Duration>, DbError> {
        let start = window_start(now);
        if self.take(&ip_counter_key(ip), start, IP_LIMIT).await? {
            Ok(Ok(()))
        } else {
            Ok(Err(clock::until(now, clock::add(start, WINDOW))))
        }
    }

    /// Counts one email to a normalized (slug, email) pair; `false` when the pair has used its
    /// [`ADDRESS_LIMIT`] in the window of `now`.
    async fn take_address(&self, slug: &str, email: &str, now: Timestamp) -> Result<bool, DbError> {
        self.take(
            &address_counter_key(slug, email),
            window_start(now),
            ADDRESS_LIMIT,
        )
        .await
    }

    /// Deletes every window that ended before `now` (system cleanup).
    pub async fn purge_expired(&self, now: Timestamp) -> Result<u64, DbError> {
        Ok(sqlx::query(PURGE)
            .bind(window_start(now).as_second())
            .execute(&self.pool)
            .await?
            .rows_affected())
    }

    async fn take(&self, key: &[u8; 32], start: Timestamp, limit: i32) -> Result<bool, DbError> {
        take_window(&self.pool, key, start, limit).await
    }
}

/// Counts one use of `key` in the window that starts at `start`; `false` when the key has used
/// its `limit` there. The fixed-window counters of ADR 0003 §2, shared by every limit that keys
/// on hashes with its own domain prefix (password reset links, privacy portal links).
pub(crate) async fn take_window(
    executor: impl sqlx::PgExecutor<'_>,
    key: &[u8; 32],
    start: Timestamp,
    limit: i32,
) -> Result<bool, DbError> {
    take_window_weighted(executor, key, start, 1, limit).await
}

/// [`take_window`] for `weight` uses at once, all or none. One statement with no read before it,
/// so processes that share the database never admit more than `limit`.
pub(crate) async fn take_window_weighted(
    executor: impl sqlx::PgExecutor<'_>,
    key: &[u8; 32],
    start: Timestamp,
    weight: i32,
    limit: i32,
) -> Result<bool, DbError> {
    let taken: Option<i32> = sqlx::query_scalar(TAKE)
        .bind(&key[..])
        .bind(start.as_second())
        .bind(limit)
        .bind(weight)
        .fetch_optional(executor)
        .await?;
    Ok(taken.is_some())
}

/// A reset link to send: the token (for the email only) and who it goes to. `Debug` never shows
/// the token, the email, or the name.
pub struct ResetLink {
    pub token: LinkToken,
    pub organization_id: OrganizationId,
    pub user_id: UserId,
    /// Personal data: never log it.
    pub email: String,
    pub display_name: String,
    pub organization_name: String,
}

impl std::fmt::Debug for ResetLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResetLink")
            .field("organization_id", &self.organization_id)
            .field("user_id", &self.user_id)
            .finish_non_exhaustive()
    }
}

const FIND_ACCOUNT: &str = "\
SELECT u.organization_id, u.id, u.email, u.display_name, u.status, o.name AS organization_name
FROM organizations o
JOIN users u ON u.organization_id = o.id AND u.email = $2
WHERE o.slug = $1";

/// Prepares the reset link of the account named by `slug` and `email` at `now`, or returns
/// `None`: for an unknown organization or email, a deactivated user, or an address that has had
/// [`ADDRESS_LIMIT`] links this hour. The account lookup is system scope; the token is stored in
/// the user's own tenant transaction, under the user's authorization lock; a lock not granted
/// within `lock_timeout` stores nothing and fails with [`DbError::LockTimeout`].
pub async fn prepare(
    pool: &PgPool,
    slug: &str,
    email: &str,
    now: Timestamp,
    lock_timeout: Duration,
) -> Result<Option<ResetLink>, DbError> {
    let slug = normalize_slug(slug);
    let email = normalize_email(email);
    let mut tx = SystemTx::begin(pool).await?;
    let row = sqlx::query(FIND_ACCOUNT)
        .bind(&slug)
        .bind(&email)
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let status: String = row.try_get("status")?;
    if UserStatus::parse(&status) != Some(UserStatus::Active) {
        return Ok(None);
    }
    if !ResetThrottle::new(pool.clone())
        .take_address(&slug, &email, now)
        .await?
    {
        return Ok(None);
    }
    let link = ResetLink {
        token: LinkToken::generate(),
        organization_id: OrganizationId::from_uuid(row.try_get("organization_id")?),
        user_id: UserId::from_uuid(row.try_get("id")?),
        email: row.try_get("email")?,
        display_name: row.try_get("display_name")?,
        organization_name: row.try_get("organization_name")?,
    };
    // Guarded, so `READ COMMITTED`: after the lock, `replace` sees the link that the request
    // before this one committed.
    let scope = TenantScope::new(link.organization_id);
    let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
    repo::authorization::lock_user(&mut tx, link.user_id).await?;
    repo::password_resets::replace(
        &mut tx,
        link.user_id,
        link.token.hash(),
        now,
        clock::add(now, VALIDITY),
    )
    .await?;
    tx.commit().await?;
    Ok(Some(link))
}

/// Why a confirmation failed. Carries IDs only, safe to log.
#[derive(Debug, thiserror::Error)]
pub enum ConfirmError {
    /// The token is unknown, expired, used, or replaced by a newer one; it ended when another link
    /// confirmed a reset or the signed-in user changed the password; or its user is deactivated.
    #[error("the password reset token is not valid")]
    InvalidToken,
    /// The new password breaks the password rules. Nothing changed and the token still works.
    #[error("the new password is invalid")]
    InvalidPassword(Invalid),
    #[error("hashing the password failed")]
    Hashing,
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<sqlx::Error> for ConfirmError {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(err.into())
    }
}

/// A confirmed reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Confirmed {
    pub organization_id: OrganizationId,
    pub user_id: UserId,
    /// How many sessions of the user ended.
    pub sessions_ended: u64,
}

const FIND_TOKEN: &str = "\
SELECT t.id, t.organization_id, t.user_id, u.email, u.status
FROM password_reset_tokens t
JOIN users u ON u.organization_id = t.organization_id AND u.id = t.user_id
WHERE t.token_hash = $1 AND t.used_at IS NULL
  AND t.expires_at > to_timestamp($2::float8 / 1000000)";

/// Sets the password of the user whose reset token is `token`, at `now`, and ends every session
/// and every other reset link of that user. The token works once.
pub async fn confirm(
    pool: &PgPool,
    passwords: Arc<dyn PasswordHasher>,
    token: &LinkToken,
    new_password: Secret<String>,
    now: Timestamp,
) -> Result<Confirmed, ConfirmError> {
    let mut tx = SystemTx::begin(pool).await?;
    let row = sqlx::query(FIND_TOKEN)
        .bind(&token.hash()[..])
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    let row = row.ok_or(ConfirmError::InvalidToken)?;
    let status: String = row.try_get("status")?;
    if UserStatus::parse(&status) != Some(UserStatus::Active) {
        return Err(ConfirmError::InvalidToken);
    }
    let token_id: Uuid = row.try_get("id")?;
    let organization_id = OrganizationId::from_uuid(row.try_get("organization_id")?);
    let user_id = UserId::from_uuid(row.try_get("user_id")?);
    let email: String = row.try_get("email")?;
    validate::new_password(new_password.expose(), &email).map_err(ConfirmError::InvalidPassword)?;
    let hash = tokio::task::spawn_blocking(move || passwords.hash(new_password.expose()))
        .await
        .map_err(|_| ConfirmError::Hashing)?
        .map_err(|_| ConfirmError::Hashing)?;

    // `READ COMMITTED` whatever the database's default: each revocation below must see the keys
    // and sessions committed while this waited for the authorization lock.
    let mut tx = TenantTx::begin_read_committed(pool, &TenantScope::new(organization_id)).await?;
    // The authorization lock is the first lock of this writer (ADR 0014 A1):
    // it serializes with a sign-in that holds the user row and with an
    // erasure's final phase, held through commit.
    repo::authorization::lock_user(&mut tx, user_id).await?;
    // Every MCP key of the user goes with their sessions, before the `users` write
    // (ADR 0020 B1). A refused token rolls the revocation back.
    mcp_keys::revoke_all_for_user(&mut tx, user_id, Actor::User(user_id), None, now).await?;
    if !repo::password_resets::consume(&mut tx, token_id, token.hash(), now).await? {
        return Err(ConfirmError::InvalidToken);
    }
    // The user's other links go with this one.
    repo::password_resets::delete_unused(&mut tx, user_id).await?;
    repo::users::set_password_hash(&mut tx, user_id, &hash).await?;
    // Revoke after the hash write, in the same transaction: a sign-in that
    // committed its session while this waited on the user row sees it here.
    let sessions_ended = repo::sessions::revoke_for_user(&mut tx, user_id, None, now).await?;
    // Proposal rows come after session rows in the lock order (ADR 0020 B1).
    gate_proposals::cancel_for_user_keys(&mut tx, user_id, now).await?;
    tx.commit().await?;
    Ok(Confirmed {
        organization_id,
        user_id,
        sessions_ended,
    })
}

/// System scope: deletes every reset token that expired or was used before `now`.
pub async fn purge_expired_tokens(pool: &PgPool, now: Timestamp) -> Result<u64, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let deleted = sqlx::query(
        "DELETE FROM password_reset_tokens
         WHERE expires_at <= to_timestamp($1::float8 / 1000000) OR used_at IS NOT NULL",
    )
    .bind(micros(now))
    .execute(tx.conn())
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_are_whole_utc_hours() {
        let at = |s: &str| s.parse::<Timestamp>().unwrap();
        assert_eq!(
            window_start(at("2026-11-30T10:59:59Z")),
            at("2026-11-30T10:00:00Z")
        );
        assert_eq!(
            window_start(at("2026-11-30T11:00:00Z")),
            at("2026-11-30T11:00:00Z")
        );
    }

    #[test]
    fn keys_separate_their_inputs_and_differ_from_the_login_keys() {
        let a = address_counter_key("acme", "ana@example.com");
        assert_ne!(a, address_counter_key("acmeana", "@example.com"));
        assert_ne!(a, address_counter_key("acme", "ana@example.org"));
        assert_ne!(
            a,
            crate::auth::throttle::account_key("acme", "ana@example.com")
        );
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        assert_ne!(ip_counter_key(ip), ip_key(ip));
        assert_eq!(
            ip_counter_key("::ffff:192.0.2.1".parse().unwrap()),
            ip_counter_key(ip)
        );
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_counter_keys_are_fixed() {
        assert_eq!(
            hex::encode(ip_counter_key("203.0.113.7".parse().unwrap())),
            "897dc0eae741e9a139f6ffcca245c6c2cfd98fa0b0e49a15dbab5978713edb34"
        );
        assert_eq!(
            hex::encode(address_counter_key("acme", "ana@example.com")),
            "fbfd98567ecd4523c425d98b9f2ab13b45b4757f9e4f6433c91de24233c4d4c1"
        );
    }
}
