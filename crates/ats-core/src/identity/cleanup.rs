//! The purge of the phone-proof tables (ADR 0010 section 5, **Expiry and erasure** and **Tables**).
//!
//! Every statement is system scope and conditional on time alone:
//!
//! - a selection goes after its own expiry, a challenge after its expiry **and only when no
//!   selection of it is left** (the redemption of a selection writes an evidence link whose parent
//!   is the challenge), so a purge between the two expiries makes no selection unusable;
//! - a budget row goes when both its buckets are full again at the clock of the purge, and a
//!   `sends` row when its UTC day is not today, so each ages out within 25 hours of its last use;
//! - the buckets and the sends are never touched by a challenge's deletion, a revocation or an
//!   erasure: those rows are the memory the limits depend on.

use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;

use crate::db::DbError;
use crate::identity::delivery::day_of;
use crate::identity::notice::RETAIN_CLOSED;
use crate::repo::micros;
use crate::tenancy::SystemTx;

/// A challenge or a selection is kept this long after its expiry, so that a worker that is
/// resolving its delivery or a redemption that started before the expiry finds it.
pub const GRACE: SignedDuration = SignedDuration::from_hours(1);

/// What one [`purge_expired`] call deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PurgeReport {
    pub selections: u64,
    pub challenges: u64,
    pub budgets: u64,
    pub sends: u64,
    pub quotas: u64,
    pub notices: u64,
}

/// Deletes what has aged out at `now`.
pub async fn purge_expired(pool: &PgPool, now: Timestamp) -> Result<PurgeReport, DbError> {
    const SELECTIONS: &str = "DELETE FROM identity_selections
WHERE expires_at <= to_timestamp($1::float8 / 1000000)";
    const CHALLENGES: &str = "DELETE FROM identity_challenges c
WHERE c.expires_at <= to_timestamp($1::float8 / 1000000)
  AND NOT EXISTS (SELECT 1 FROM identity_selections s WHERE s.challenge_id = c.id)";
    const BUDGETS: &str = "DELETE FROM identity_phone_budget
WHERE LEAST(10, guess_tokens
        + 10 * GREATEST(0, extract(epoch FROM to_timestamp($1::float8 / 1000000) - updated_at)) / 3600) >= 10
  AND LEAST(2, issue_tokens
        + 3 * GREATEST(0, extract(epoch FROM to_timestamp($1::float8 / 1000000) - updated_at)) / 3600) >= 2";
    const SENDS: &str = "DELETE FROM identity_phone_sends WHERE day < $1::date";
    const QUOTAS: &str = "DELETE FROM identity_send_quota WHERE day < $1::date";
    const NOTICES: &str = "DELETE FROM privacy_notices
WHERE outcome <> 'pending' AND closed_at < to_timestamp($1::float8 / 1000000)";
    let expired = now.checked_sub(GRACE).unwrap_or(Timestamp::UNIX_EPOCH);
    let retained = now
        .checked_sub(RETAIN_CLOSED)
        .unwrap_or(Timestamp::UNIX_EPOCH);
    let today = day_of(now);
    let mut tx = SystemTx::begin(pool).await?;
    let mut run =
        async |query: &'static str, bind_time: Option<Timestamp>| -> Result<u64, DbError> {
            let statement = sqlx::query(query);
            let statement = match bind_time {
                Some(at) => statement.bind(micros(at)),
                None => statement.bind(today.as_str()),
            };
            Ok(statement.execute(tx.conn()).await?.rows_affected())
        };
    // Selections first: a challenge stays while one of its selections does.
    let selections = run(SELECTIONS, Some(expired)).await?;
    let challenges = run(CHALLENGES, Some(expired)).await?;
    let budgets = run(BUDGETS, Some(now)).await?;
    let sends = run(SENDS, None).await?;
    let quotas = run(QUOTAS, None).await?;
    let notices = run(NOTICES, Some(retained)).await?;
    tx.commit().await?;
    Ok(PurgeReport {
        selections,
        challenges,
        budgets,
        sends,
        quotas,
        notices,
    })
}
