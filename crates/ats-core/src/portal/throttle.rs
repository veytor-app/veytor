//! Magic link limits (consent and privacy spec §7.3; ADR 0004 §6): at most [`IP_LIMIT`] requests
//! per client IP and [`ADDRESS_LIMIT`] emails per (organization slug, email) per one-hour UTC
//! window, the password reset limits.
//!
//! Both counters live in the fixed-window table of ADR 0003 §2 under their own key prefix. They
//! are keyed on what the request submitted (the normalized slug and email, and the client IP),
//! never on whether an organization or a candidate exists, so an unknown address reaches its
//! limit after exactly as many requests as a known one (decision B1).

use std::net::IpAddr;
use std::time::Duration;

use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::ai::clock;
use crate::auth::password_reset::{WINDOW, take_window, window_start};
use crate::auth::throttle::ip_key;
use crate::db::DbError;

/// Link requests per client IP per window; beyond it, `429`.
pub const IP_LIMIT: i32 = 20;
/// Link emails per (organization slug, email) per window; beyond it, nothing is sent.
pub const ADDRESS_LIMIT: i32 = 3;

/// The counter key of a client IP, separate from every other limit's key for the address.
pub fn ip_counter_key(ip: IpAddr) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"talvoro.portal-link.ip.v1\0");
    hasher.update(ip_key(ip));
    hasher.finalize().into()
}

/// The counter key of a normalized (slug, email) pair: SHA-256 over a domain prefix and both
/// values, each length-prefixed so that no two pairs share an input.
pub fn address_counter_key(normalized_slug: &str, normalized_email: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"talvoro.portal-link.address.v1\0");
    for part in [normalized_slug, normalized_email] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    hasher.finalize().into()
}

/// The link counters in PostgreSQL, shared by every API process.
#[derive(Debug, Clone)]
pub struct PortalLinkThrottle {
    pool: PgPool,
}

impl PortalLinkThrottle {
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
        if take_window(&self.pool, &ip_counter_key(ip), start, IP_LIMIT).await? {
            Ok(Ok(()))
        } else {
            Ok(Err(clock::until(now, clock::add(start, WINDOW))))
        }
    }

    /// Counts one request for a normalized (slug, email) pair; `false` when the pair has used
    /// its [`ADDRESS_LIMIT`] in the window of `now`. Called for every request, whether or not
    /// the pair names a candidate.
    pub async fn take_address(
        &self,
        normalized_slug: &str,
        normalized_email: &str,
        now: Timestamp,
    ) -> Result<bool, DbError> {
        take_window(
            &self.pool,
            &address_counter_key(normalized_slug, normalized_email),
            window_start(now),
            ADDRESS_LIMIT,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_differ_from_the_password_reset_keys_for_the_same_input() {
        let ip: IpAddr = "192.0.2.1".parse().unwrap();
        assert_ne!(
            ip_counter_key(ip),
            crate::auth::password_reset::ip_counter_key(ip)
        );
        assert_ne!(
            address_counter_key("acme", "ana@example.com"),
            crate::auth::password_reset::address_counter_key("acme", "ana@example.com")
        );
        assert_ne!(
            address_counter_key("acme", "ana@example.com"),
            address_counter_key("acmeana", "@example.com")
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
            "3048448845dceaf7384f756e64f435dbd13627f7108fc9b925041dbaeeeabc44"
        );
        assert_eq!(
            hex::encode(address_counter_key("acme", "ana@example.com")),
            "b157ba2bada9481fd52f80c2fae69b6fe95512ec0156ec6fee8b75d9d6479b36"
        );
    }
}
