//! The organization's budget of talent ranking rows in its AI audit chain (ADR 0012 section 3).
//!
//! Every search page appends one row per candidate it shows, and every append of an organization
//! queues on one chain head, so the rows are admitted before they are written: one reservation
//! per request, before any lock. Weight that a page does not use is not given back.
//!
//! A minute holds the whole quota and each of its 10-second parts a quarter of it, so no 20
//! seconds hold more than three quarters. The counters are the fixed windows of ADR 0003 §2.

use std::time::Duration;

use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};

use crate::ai::clock;
use crate::auth::password_reset::take_window_weighted;
use crate::db::DbError;
use crate::ids::OrganizationId;

/// The default of `TALENT_AI_AUDIT_ENTRIES_PER_MINUTE_PER_ORG`.
pub const DEFAULT_ENTRIES_PER_MINUTE: u32 = 6_000;

/// The two windows: their length in seconds and the divisor of the minute's quota. Each has its
/// own key, because both start at the top of a minute. Always taken in this order.
const WINDOWS: [(i64, u32); 2] = [(60, 1), (10, 4)];

fn counter_key(organization: OrganizationId, seconds: i64) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(format!("talent.ai_audit:{seconds}s:"));
    hasher.update(organization.as_uuid().as_bytes());
    hasher.finalize().into()
}

/// Reserves `rows` chain rows for `organization` at `now`, in both windows or in neither.
/// `Err` holds how long until the full window ends.
pub async fn reserve(
    pool: &PgPool,
    organization: OrganizationId,
    rows: u32,
    per_minute: u32,
    now: Timestamp,
) -> Result<Result<(), Duration>, DbError> {
    let mut tx = pool.begin().await?;
    let taken = reserve_on(&mut tx, organization, rows, per_minute, now).await?;
    match taken {
        Ok(()) => tx.commit().await?,
        Err(_) => tx.rollback().await?,
    }
    Ok(taken)
}

/// [`reserve`] in the caller's transaction, which it must roll back on `Err`: the first window
/// may already hold the rows.
pub(super) async fn reserve_on(
    connection: &mut PgConnection,
    organization: OrganizationId,
    rows: u32,
    per_minute: u32,
    now: Timestamp,
) -> Result<Result<(), Duration>, DbError> {
    for (seconds, divisor) in WINDOWS {
        let second = now.as_second();
        let start = Timestamp::from_second(second - second.rem_euclid(seconds)).unwrap_or(now);
        let taken = take_window_weighted(
            &mut *connection,
            &counter_key(organization, seconds),
            start,
            i32::try_from(rows).unwrap_or(i32::MAX),
            i32::try_from(per_minute / divisor).unwrap_or(i32::MAX),
        )
        .await?;
        if !taken {
            let end = clock::add(start, Duration::from_secs(seconds.unsigned_abs()));
            return Ok(Err(clock::until(now, end)));
        }
    }
    Ok(Ok(()))
}
