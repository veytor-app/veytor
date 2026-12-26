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
//!
//! An erasure locks the same selections, holders, evidence links and challenges, so the purge of
//! those waits for none of them: it takes each row `SKIP LOCKED`, deletes only the challenges of
//! which it holds every row, and leaves a busy one for the next run. It commits before it goes on
//! to the other tables, so it holds none of these rows while it can wait.

use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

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
    let (selections, challenges) = purge_proofs(pool, expired).await?;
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

/// Deletes the selections and then the challenges that expired at `expired`, with what each
/// challenge's deletion cascades to. Returns how many of each it deleted.
async fn purge_proofs(pool: &PgPool, expired: Timestamp) -> Result<(u64, u64), DbError> {
    const SELECTIONS: &str = "DELETE FROM identity_selections WHERE id IN (
    SELECT id FROM identity_selections WHERE expires_at <= to_timestamp($1::float8 / 1000000)
    FOR UPDATE SKIP LOCKED)";
    // The order of the erasure: the holders, the evidence links, then the challenge.
    const CHILDREN: [&str; 2] = [
        "SELECT 1 FROM identity_delivery_holders h
JOIN identity_challenges c ON c.id = h.challenge_id
WHERE c.expires_at <= to_timestamp($1::float8 / 1000000)
FOR UPDATE OF h SKIP LOCKED",
        "SELECT 1 FROM identity_evidence_links e
JOIN identity_challenges c ON c.id = e.challenge_id
WHERE c.expires_at <= to_timestamp($1::float8 / 1000000)
FOR UPDATE OF e SKIP LOCKED",
    ];
    const LOCK: &str = "SELECT id FROM identity_challenges c
WHERE c.expires_at <= to_timestamp($1::float8 / 1000000)
  AND NOT EXISTS (SELECT 1 FROM identity_selections s WHERE s.challenge_id = c.id)
FOR UPDATE SKIP LOCKED";
    // A locked challenge gains no row, so it is held whole when as many of its rows can be
    // locked as it has. The deliveries have no lock of the erasure's to follow.
    const DELETE: &str = "DELETE FROM identity_challenges c
WHERE c.id = ANY($1)
  AND NOT EXISTS (SELECT 1 FROM identity_selections s WHERE s.challenge_id = c.id)
  AND (SELECT count(*) FROM identity_delivery_holders WHERE challenge_id = c.id)
    = (SELECT count(*) FROM (SELECT 1 FROM identity_delivery_holders
        WHERE challenge_id = c.id FOR UPDATE SKIP LOCKED) held)
  AND (SELECT count(*) FROM identity_evidence_links WHERE challenge_id = c.id)
    = (SELECT count(*) FROM (SELECT 1 FROM identity_evidence_links
        WHERE challenge_id = c.id FOR UPDATE SKIP LOCKED) held)
  AND (SELECT count(*) FROM identity_deliveries WHERE challenge_id = c.id)
    = (SELECT count(*) FROM (SELECT 1 FROM identity_deliveries
        WHERE challenge_id = c.id FOR UPDATE SKIP LOCKED) held)";
    let at = micros(expired);
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let selections = sqlx::query(SELECTIONS)
        .bind(at)
        .execute(tx.conn())
        .await?
        .rows_affected();
    for statement in CHILDREN {
        sqlx::query(statement).bind(at).execute(tx.conn()).await?;
    }
    let held: Vec<Uuid> = sqlx::query_scalar(LOCK)
        .bind(at)
        .fetch_all(tx.conn())
        .await?;
    let challenges = sqlx::query(DELETE)
        .bind(held)
        .execute(tx.conn())
        .await?
        .rows_affected();
    tx.commit().await?;
    Ok((selections, challenges))
}
