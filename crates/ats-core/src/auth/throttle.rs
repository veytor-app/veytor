//! Login throttling (spec §7.3, decision P9; ADR 0003 §2).
//!
//! Failed sign-ins are counted in PostgreSQL, shared by every API process, in fixed 15-minute
//! UTC windows: at most [`ACCOUNT_LIMIT`] per (organization slug, email) and [`IP_LIMIT`] per
//! client IP. A counter row is keyed by a SHA-256 of its subject with a domain prefix, never the
//! slug, email, or address in clear.
//!
//! An attempt first *reserves* one failure on both counters, each with one atomic
//! `INSERT … ON CONFLICT … DO UPDATE … WHERE failures < limit RETURNING`, so concurrent attempts
//! can never pass a full counter, and the password is not verified when either is full.
//! A failed attempt keeps both reservations. A successful one deletes the (slug, email) counter
//! and gives the IP reservation back, so successful sign-ins never count toward the per-IP limit.
//! OIDC uses the same per-IP counter without a reservation for a slug and email pair.

use std::net::IpAddr;
use std::time::Duration;

use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::ai::clock;
use crate::db::DbError;
use crate::ids::{ApiKeyId, UserId};

/// The length of a throttling window.
pub const WINDOW: Duration = Duration::from_secs(15 * 60);
/// Failed sign-ins per (organization slug, email) per window.
pub const ACCOUNT_LIMIT: i32 = 5;
/// Failed sign-ins per client IP per window.
pub const IP_LIMIT: i32 = 50;

/// Which limit an attempt hit. Safe to log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrottleLimit {
    /// The (organization slug, email) pair.
    Account,
    /// The client IP.
    Ip,
}

impl ThrottleLimit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Ip => "ip",
        }
    }
}

/// An attempt over a limit. The client may retry after `retry_after`, when the window ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Throttled {
    pub limit: ThrottleLimit,
    pub retry_after: Duration,
}

/// The two counter keys of one attempt.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AttemptKeys {
    account: [u8; 32],
    ip: [u8; 32],
}

impl std::fmt::Debug for AttemptKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AttemptKeys")
    }
}

impl AttemptKeys {
    /// Keys for a normalized slug and email ([`super::validate::normalize_slug`],
    /// [`super::validate::normalize_email`]) and the client IP.
    pub fn new(normalized_slug: &str, normalized_email: &str, client_ip: IpAddr) -> Self {
        Self {
            account: account_key(normalized_slug, normalized_email),
            ip: ip_key(client_ip),
        }
    }
}

/// The counter key of a (slug, email) pair: SHA-256 over a domain prefix and both values, each
/// length-prefixed so that no two pairs share an input.
pub fn account_key(normalized_slug: &str, normalized_email: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"talvoro.login-throttle.account.v1\0");
    for part in [normalized_slug, normalized_email] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.finalize().into()
}

/// The counter key of a client IP. IPv4-mapped IPv6 addresses count as their IPv4 address.
pub fn ip_key(ip: IpAddr) -> [u8; 32] {
    let canonical = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    let mut hasher = Sha256::new();
    hasher.update(b"talvoro.login-throttle.ip.v1\0");
    hasher.update(canonical.to_string().as_bytes());
    hasher.finalize().into()
}

/// The start of the window that contains `now`.
pub fn window_start(now: Timestamp) -> Timestamp {
    let secs = now.as_second();
    let window = WINDOW.as_secs() as i64;
    Timestamp::from_second(secs - secs.rem_euclid(window)).expect("in range")
}

/// One reserved attempt, to settle with [`LoginThrottle::succeeded`] or leave as a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct Reservation {
    keys: AttemptKeys,
    window_start: Timestamp,
}

/// One reservation on the shared per-IP counter, released when the OIDC start does not fail
/// because SSO is unavailable for that organization or domain.
#[derive(Debug)]
#[must_use]
pub struct IpReservation {
    key: [u8; 32],
    window_start: Timestamp,
}

const RESERVE: &str = "\
INSERT INTO login_throttle_windows AS w (key_hash, window_start, failures)
VALUES ($1, to_timestamp($2), 1)
ON CONFLICT (key_hash, window_start) DO UPDATE
    SET failures = w.failures + 1
    WHERE w.failures < $3
RETURNING w.failures";

const RELEASE: &str = "\
UPDATE login_throttle_windows SET failures = GREATEST(failures - 1, 0)
WHERE key_hash = $1 AND window_start = to_timestamp($2)";

const CLEAR: &str = "DELETE FROM login_throttle_windows WHERE key_hash = $1";

const PURGE: &str = "DELETE FROM login_throttle_windows WHERE window_start < to_timestamp($1)";

/// The most `tools/call` requests one MCP principal may make in one minute (MCP spec §6.2).
pub const MCP_CALL_LIMIT: i32 = 120;
/// The window of the MCP call limit.
pub const MCP_CALL_WINDOW: Duration = Duration::from_secs(60);

/// Who an MCP call is counted against: a key, or the user of a session call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpCaller {
    Key(ApiKeyId),
    Session(UserId),
}

impl McpCaller {
    fn key(self) -> [u8; 32] {
        let (kind, id) = match self {
            Self::Key(id) => (b'k', id.as_uuid()),
            Self::Session(id) => (b's', id.as_uuid()),
        };
        let mut hasher = Sha256::new();
        hasher.update(b"talvoro.mcp-calls.v1\0");
        hasher.update([kind]);
        hasher.update(id.as_bytes());
        hasher.finalize().into()
    }
}

/// The `tools/call` limit, counted like the sign-in limits in fixed windows shared by every API
/// process. Its rows use the same table, under their own key domain, so the same cleanup purges
/// them.
#[derive(Debug, Clone)]
pub struct McpCallLimit {
    pool: PgPool,
}

impl McpCallLimit {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// How long until `caller` may call again, or `None` when the current window has room.
    /// Writes nothing, so a request over the limit is refused before its body is read.
    pub async fn exhausted(
        &self,
        caller: McpCaller,
        now: Timestamp,
    ) -> Result<Option<Duration>, DbError> {
        let start = mcp_window_start(now);
        let calls: Option<i32> = sqlx::query_scalar(COUNT)
            .bind(&caller.key()[..])
            .bind(start.as_second())
            .fetch_optional(&self.pool)
            .await?;
        Ok((calls.unwrap_or(0) >= MCP_CALL_LIMIT).then(|| mcp_retry_after(start, now)))
    }

    /// Counts one call, or reports how long until the next one: one atomic statement, so
    /// concurrent calls never pass a full window.
    pub async fn take(
        &self,
        caller: McpCaller,
        now: Timestamp,
    ) -> Result<Result<(), Duration>, DbError> {
        let start = mcp_window_start(now);
        let taken = LoginThrottle::new(self.pool.clone())
            .take(&caller.key(), start, MCP_CALL_LIMIT)
            .await?;
        Ok(if taken {
            Ok(())
        } else {
            Err(mcp_retry_after(start, now))
        })
    }
}

fn mcp_window_start(now: Timestamp) -> Timestamp {
    let secs = now.as_second();
    let window = MCP_CALL_WINDOW.as_secs() as i64;
    Timestamp::from_second(secs - secs.rem_euclid(window)).expect("in range")
}

fn mcp_retry_after(start: Timestamp, now: Timestamp) -> Duration {
    clock::until(now, clock::add(start, MCP_CALL_WINDOW))
}

const COUNT: &str = "\
SELECT failures FROM login_throttle_windows
WHERE key_hash = $1 AND window_start = to_timestamp($2)";

/// The counters in PostgreSQL. The table holds no tenant data, so it needs no tenant scope.
#[derive(Debug, Clone)]
pub struct LoginThrottle {
    pool: PgPool,
}

impl LoginThrottle {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Reserves one failure on both counters of the window that contains `now`, or reports the
    /// limit that is full. Nothing stays reserved when it returns [`Throttled`].
    pub async fn reserve(
        &self,
        keys: AttemptKeys,
        now: Timestamp,
    ) -> Result<Result<Reservation, Throttled>, DbError> {
        let start = window_start(now);
        if !self.take(&keys.account, start, ACCOUNT_LIMIT).await? {
            return Ok(Err(limit_reached(ThrottleLimit::Account, start, now)));
        }
        if !self.take(&keys.ip, start, IP_LIMIT).await? {
            self.release(&keys.account, start).await?;
            return Ok(Err(limit_reached(ThrottleLimit::Ip, start, now)));
        }
        Ok(Ok(Reservation {
            keys,
            window_start: start,
        }))
    }

    /// Settles a successful sign-in: the pair's failures are cleared in every window, and the
    /// IP reservation is given back.
    pub async fn succeeded(&self, reservation: Reservation) -> Result<(), DbError> {
        sqlx::query(CLEAR)
            .bind(&reservation.keys.account[..])
            .execute(&self.pool)
            .await?;
        self.release(&reservation.keys.ip, reservation.window_start)
            .await
    }

    /// Gives back one attempt that proved nothing, on both counters of its window. Earlier
    /// failures stay.
    pub async fn release_attempt(&self, reservation: Reservation) -> Result<(), DbError> {
        self.release(&reservation.keys.account, reservation.window_start)
            .await?;
        self.release(&reservation.keys.ip, reservation.window_start)
            .await
    }

    /// Reserves one failure against the shared per-IP limit, leaving account counters untouched.
    pub async fn reserve_ip(
        &self,
        ip: IpAddr,
        now: Timestamp,
    ) -> Result<Result<IpReservation, Throttled>, DbError> {
        let start = window_start(now);
        let key = ip_key(ip);
        if !self.take(&key, start, IP_LIMIT).await? {
            return Ok(Err(limit_reached(ThrottleLimit::Ip, start, now)));
        }
        Ok(Ok(IpReservation {
            key,
            window_start: start,
        }))
    }

    /// Gives back an OIDC request's reservation in the window where it was made.
    pub async fn release_ip(&self, reservation: IpReservation) -> Result<(), DbError> {
        self.release(&reservation.key, reservation.window_start)
            .await
    }

    /// Deletes every window that ended before `now` (system cleanup).
    pub async fn purge_expired(&self, now: Timestamp) -> Result<u64, DbError> {
        let current = window_start(now);
        let result = sqlx::query(PURGE)
            .bind(current.as_second())
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected())
    }

    async fn take(&self, key: &[u8; 32], start: Timestamp, limit: i32) -> Result<bool, DbError> {
        let taken: Option<i32> = sqlx::query_scalar(RESERVE)
            .bind(&key[..])
            .bind(start.as_second())
            .bind(limit)
            .fetch_optional(&self.pool)
            .await?;
        Ok(taken.is_some())
    }

    async fn release(&self, key: &[u8; 32], start: Timestamp) -> Result<(), DbError> {
        sqlx::query(RELEASE)
            .bind(&key[..])
            .bind(start.as_second())
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

fn limit_reached(limit: ThrottleLimit, start: Timestamp, now: Timestamp) -> Throttled {
    Throttled {
        limit,
        retry_after: clock::until(now, clock::add(start, WINDOW)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_are_fixed_quarter_hours_in_utc() {
        let at = |s: &str| s.parse::<Timestamp>().unwrap();
        assert_eq!(
            window_start(at("2026-11-30T10:29:59Z")),
            at("2026-11-30T10:15:00Z")
        );
        assert_eq!(
            window_start(at("2026-11-30T10:30:00Z")),
            at("2026-11-30T10:30:00Z")
        );
    }

    #[test]
    fn keys_separate_their_inputs_and_never_contain_them() {
        let a = account_key("acme", "ana@example.com");
        assert_ne!(a, account_key("acmeana", "@example.com"));
        assert_ne!(a, account_key("acme", "ana@example.org"));
        assert_ne!(
            ip_key("192.0.2.1".parse().unwrap()),
            ip_key("192.0.2.2".parse().unwrap())
        );
        assert_eq!(
            ip_key("::ffff:192.0.2.1".parse().unwrap()),
            ip_key("192.0.2.1".parse().unwrap())
        );
        assert!(!a.windows(4).any(|w| w == b"acme"));
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_counter_keys_are_fixed() {
        assert_eq!(
            hex::encode(ip_key("203.0.113.7".parse().unwrap())),
            "4b5b5cd6ec4ac83e0e05f38dfced05190b41c97391c4640fd814689816ce5d99"
        );
        assert_eq!(
            hex::encode(account_key("acme", "ana@example.com")),
            "17fa4c6f4113ea78d16fb34fdebb5c06b37cc31054130317f8072df615c43c05"
        );
        assert_eq!(
            hex::encode(McpCaller::Key(ApiKeyId::from_uuid(uuid::Uuid::from_u128(1))).key()),
            "8e98cad41b68c554c8c55a00792be1c3748e276460973a98b7bbcda6842b63cf"
        );
        assert_eq!(
            hex::encode(McpCaller::Session(UserId::from_uuid(uuid::Uuid::from_u128(1))).key()),
            "f8d3e1a72e5106d234d1535e45952baf66e882304b0bd4d12d8ba15748b821a0"
        );
    }
}
