//! `object_deletions`, the scheduled object deletions (offers and onboarding spec §7.17, which
//! amends the consent and privacy spec §5.7.1 and ADR 0004 §7): one row per deletion intent, the
//! stored object to delete, why, and when it is due. A writer inserts its rows in the transaction
//! of their cause and enqueues nothing; a row is deleted once its object is gone. An erasure's
//! rows also name its request. Object keys hold no personal data.
//!
//! "Due" is read on the database clock ([`DueClock::Database`]), so writers and workers on
//! different hosts agree on it; tests inject a clock instead.

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::ai::Clock;
use crate::db::DbError;
use crate::repo::{micros, record_query, tenant_sql};
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

/// Why an object is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeletionReason {
    /// A candidate's erasure (consent and privacy spec §7.6).
    Erasure,
    /// A newer object replaced it.
    Superseded,
    /// Staff disposed of it.
    Disposed,
    /// An upload failed its checks at confirmation.
    UploadRejected,
    /// The reconcile of an unfinished upload.
    UploadReconcile,
}

impl DeletionReason {
    pub const ALL: [Self; 5] = [
        Self::Erasure,
        Self::Superseded,
        Self::Disposed,
        Self::UploadRejected,
        Self::UploadReconcile,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Erasure => "erasure",
            Self::Superseded => "superseded",
            Self::Disposed => "disposed",
            Self::UploadRejected => "upload_rejected",
            Self::UploadReconcile => "upload_reconcile",
        }
    }
}

/// When a deletion intent is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// At once on every clock: the earlier of the intent's own time and the database clock.
    AtOnce,
    /// At this instant.
    At(Timestamp),
}

/// The clock that decides which rows are due.
#[derive(Clone, Default)]
pub enum DueClock {
    /// The database's `now()`. What the workers use outside tests.
    #[default]
    Database,
    /// An injected clock, for tests.
    Injected(Arc<dyn Clock>),
}

impl std::fmt::Debug for DueClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Database => f.write_str("Database"),
            Self::Injected(_) => f.write_str("Injected"),
        }
    }
}

impl DueClock {
    /// The bound parameter of a due check: `NULL` means the database clock.
    pub(crate) fn bind(&self) -> Option<i64> {
        match self {
            Self::Database => None,
            Self::Injected(clock) => Some(micros(clock.now())),
        }
    }
}

/// One deletion intent, as a writer queues it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDeletion<'a> {
    pub object_key: &'a ObjectKey,
    pub reason: DeletionReason,
    /// The erasure request that queued it, if any.
    pub erasure_request_id: Option<Uuid>,
    pub due: Due,
}

/// One due object still to delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDeletion {
    pub id: Uuid,
    pub object_key: ObjectKey,
    /// How many attempts to delete it have failed so far.
    pub attempts: i32,
}

/// The wait after the first failed attempt to delete an object.
pub const FIRST_RETRY_DELAY: SignedDuration = SignedDuration::from_mins(1);

/// The longest wait between two attempts to delete one object.
pub const MAX_RETRY_DELAY: SignedDuration = SignedDuration::from_hours(1);

/// How long a row waits after its `attempts`-th failed attempt (counting from 1): one minute,
/// doubling with every failure, at most an hour.
pub fn retry_delay(attempts: i32) -> SignedDuration {
    let doublings = attempts.saturating_sub(1).clamp(0, 16) as u32;
    FIRST_RETRY_DELAY
        .checked_mul(1 << doublings)
        .map_or(MAX_RETRY_DELAY, |delay| delay.min(MAX_RETRY_DELAY))
}

/// Why a deletion intent was refused.
#[derive(Debug, thiserror::Error)]
pub enum ScheduleError {
    /// The key lies outside the transaction's organization.
    #[error("an object deletion names another organization's object")]
    ForeignKey,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<ScheduleError> for DbError {
    fn from(error: ScheduleError) -> Self {
        match error {
            ScheduleError::Db(error) => error,
            ScheduleError::ForeignKey => DbError::Query(error.to_string().into()),
        }
    }
}

/// Queues `deletion` in `tx`, written at `now`. Repeating the same key, due time, and optional
/// request keeps one row. Separate requests and separate due times keep their own rows. A key
/// outside the transaction's organization is refused.
///
/// Object keys are never reused: a writer queues the deletion of a key it built for one object.
/// [`settle_deadline`] relies on that, because it settles every row of a key and due time once
/// the object is gone, also one committed after the bytes were deleted.
pub async fn schedule(
    tx: &mut TenantTx,
    deletion: &NewDeletion<'_>,
    now: Timestamp,
) -> Result<(), ScheduleError> {
    const SCHEDULE: &str = "INSERT INTO object_deletions
    (id, organization_id, erasure_request_id, object_key, reason, created_at, due_at)
VALUES ($2, $1, $3, $4, $5, to_timestamp($6::float8 / 1000000),
    CASE WHEN $7::float8 IS NULL THEN LEAST(to_timestamp($6::float8 / 1000000), now())
         ELSE to_timestamp($7::float8 / 1000000) END)
ON CONFLICT (organization_id, erasure_request_id, object_key, due_at) DO NOTHING";
    let organization = tx.organization_id().as_uuid();
    if !deletion.object_key.belongs_to(organization) {
        return Err(ScheduleError::ForeignKey);
    }
    let due_at = match deletion.due {
        Due::AtOnce => None,
        Due::At(at) => Some(micros(at)),
    };
    record_query(SCHEDULE);
    sqlx::query(SCHEDULE)
        .bind(organization)
        .bind(Uuid::new_v4())
        .bind(deletion.erasure_request_id)
        .bind(deletion.object_key.as_str())
        .bind(deletion.reason.as_str())
        .bind(micros(now))
        .bind(due_at)
        .execute(tx.conn())
        .await
        .map_err(DbError::from)?;
    Ok(())
}

/// Queues `key` for deletion at once under the erasure request `request_id`.
pub(crate) async fn insert(
    tx: &mut TenantTx,
    request_id: Uuid,
    key: &ObjectKey,
    now: Timestamp,
) -> Result<(), DbError> {
    let deletion = NewDeletion {
        object_key: key,
        reason: DeletionReason::Erasure,
        erasure_request_id: Some(request_id),
        due: Due::AtOnce,
    };
    Ok(schedule(tx, &deletion, now).await?)
}

fn pending_rows(rows: Vec<(Uuid, String, i32)>) -> Result<Vec<PendingDeletion>, DbError> {
    rows.into_iter()
        .map(|(id, key, attempts)| {
            let object_key = ObjectKey::parse(&key).map_err(|_| {
                DbError::Query("object_deletions holds an invalid object key".into())
            })?;
            Ok(PendingDeletion {
                id,
                object_key,
                attempts,
            })
        })
        .collect()
}

/// Every object the erasure request `request_id` still has to delete and that is due on the
/// database clock, oldest first. A row whose last attempt failed is left out until its next
/// attempt is due ([`record_failure`]).
pub async fn pending(tx: &mut TenantTx, request_id: Uuid) -> Result<Vec<PendingDeletion>, DbError> {
    const PENDING: &str = "SELECT id, object_key, attempts FROM object_deletions
WHERE /*tenant*/organization_id = $1 AND erasure_request_id = $2 AND due_at <= now()
  AND (next_attempt_at IS NULL OR next_attempt_at <= now())
ORDER BY due_at, created_at, id";
    let rows: Vec<(Uuid, String, i32)> = sqlx::query_as(&tenant_sql(PENDING))
        .bind(tx.organization_id().as_uuid())
        .bind(request_id)
        .fetch_all(tx.conn())
        .await?;
    pending_rows(rows)
}

/// A due intent's position in the worker's ordering. The timestamps round-trip through
/// PostgreSQL text to preserve its exact precision even when the cursor row has been deleted.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct DuePosition {
    pub(crate) id: Uuid,
    due_at: String,
    created_at: String,
}

/// At most `limit` of the organization's eligible rows, oldest first, strictly after `after`.
/// A row whose last attempt failed waits for its next attempt ([`record_failure`]).
pub(crate) async fn due(
    tx: &mut TenantTx,
    clock: &DueClock,
    after: Option<&DuePosition>,
    limit: i64,
) -> Result<Vec<DuePosition>, DbError> {
    const DUE: &str = "SELECT id, due_at::text AS due_at, created_at::text AS created_at
FROM object_deletions
WHERE /*tenant*/organization_id = $1
  AND due_at <= COALESCE(to_timestamp($2::float8 / 1000000), now())
  AND (next_attempt_at IS NULL
       OR next_attempt_at <= COALESCE(to_timestamp($2::float8 / 1000000), now()))
  AND ($4::uuid IS NULL OR (due_at, created_at, id) >
      ($5::text::timestamptz, $6::text::timestamptz, $4))
ORDER BY object_deletions.due_at, object_deletions.created_at, id
LIMIT $3";
    Ok(sqlx::query_as(&tenant_sql(DUE))
        .bind(tx.organization_id().as_uuid())
        .bind(clock.bind())
        .bind(limit)
        .bind(after.map(|row| row.id))
        .bind(after.map(|row| row.due_at.as_str()))
        .bind(after.map(|row| row.created_at.as_str()))
        .fetch_all(tx.conn())
        .await?)
}

/// Which reader claims a row, and so which rows it may claim.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Claimant<'a> {
    /// The due runner: a row due on this clock ([`due`]).
    DueRun(&'a DueClock),
    /// An erasure's job: a row due on the database clock ([`pending`]).
    ErasureJob,
}

/// Claims the object and re-reads its intent under a row lock. Returns `None` when the intent
/// is gone or ineligible (not due, or waiting for its next attempt, on the claimant's clock), or
/// another transaction holds either lock. The caller deletes the object while it holds both
/// locks, then settles the deadline or records failure.
pub(crate) async fn claim(
    tx: &mut TenantTx,
    id: Uuid,
    claimant: Claimant<'_>,
) -> Result<Option<PendingDeletion>, DbError> {
    // Take the key lock before any row lock so a competing worker cannot lock a sibling row
    // while the successful deleter is settling the deadline. A hash collision only defers work.
    const LOCK_OBJECT: &str = "SELECT pg_try_advisory_xact_lock(
        hashtextextended('object_deletions:' || $1::uuid::text || ':' || object_key, 0))
FROM object_deletions
WHERE /*tenant*/organization_id = $1 AND id = $2";
    let organization = tx.organization_id().as_uuid();
    let locked: Option<bool> = sqlx::query_scalar(&tenant_sql(LOCK_OBJECT))
        .bind(organization)
        .bind(id)
        .fetch_optional(tx.conn())
        .await?;
    if locked != Some(true) {
        return Ok(None);
    }

    // The row observed by LOCK_OBJECT may have been settled before it acquired the key lock.
    const CLAIM: &str = "SELECT id, object_key, attempts FROM object_deletions
WHERE /*tenant*/organization_id = $1 AND id = $2
  AND due_at <= COALESCE(to_timestamp($3::float8 / 1000000), now())
  AND (next_attempt_at IS NULL
       OR next_attempt_at <= COALESCE(to_timestamp($3::float8 / 1000000), now()))
FOR UPDATE SKIP LOCKED";
    let clock = match claimant {
        Claimant::DueRun(clock) => clock.bind(),
        Claimant::ErasureJob => None,
    };
    let rows: Vec<(Uuid, String, i32)> = sqlx::query_as(&tenant_sql(CLAIM))
        .bind(organization)
        .bind(id)
        .bind(clock)
        .fetch_all(tx.conn())
        .await?;
    Ok(pending_rows(rows)?.pop())
}

/// Records a failed attempt to delete `deletion`'s object: one more attempt, and the next one
/// [`retry_delay`] after `clock`'s time, so the row stops coming first among the due rows. The
/// database clock is read now, after the storage call, not at the start of the transaction.
pub(crate) async fn record_failure(
    tx: &mut TenantTx,
    deletion: &PendingDeletion,
    clock: &DueClock,
) -> Result<(), DbError> {
    const FAILED: &str = "UPDATE object_deletions
SET attempts = $3,
    next_attempt_at = COALESCE(to_timestamp($4::float8 / 1000000), clock_timestamp())
        + make_interval(secs => $5::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2";
    let attempts = deletion.attempts.saturating_add(1);
    sqlx::query(&tenant_sql(FAILED))
        .bind(tx.organization_id().as_uuid())
        .bind(deletion.id)
        .bind(attempts)
        .bind(clock.bind())
        .bind(retry_delay(attempts).as_micros() as i64)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Settles the claimed intent and every association for its key and deadline once the
/// object is gone. Other deadlines keep their rows for subsequent deletions.
pub(crate) async fn settle_deadline(tx: &mut TenantTx, id: Uuid) -> Result<(), DbError> {
    const DELETE: &str = "WITH claimed_key AS (
    SELECT object_key, due_at FROM object_deletions
    WHERE /*tenant*/organization_id = $1 AND id = $2
), retired AS (
    DELETE FROM interview_pending_uploads p USING claimed_key k
    WHERE /*tenant*/p.organization_id = $1 AND p.object_key = k.object_key
      AND k.due_at >= p.created_at + interval '25 hours'
)
DELETE FROM object_deletions AS settled
USING object_deletions AS claimed
WHERE /*tenant*/claimed.organization_id = $1 AND claimed.id = $2
  AND /*tenant*/settled.organization_id = $1
  AND settled.object_key = claimed.object_key AND settled.due_at = claimed.due_at";
    sqlx::query(&tenant_sql(DELETE))
        .bind(tx.organization_id().as_uuid())
        .bind(id)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The erasure requests that still have a row written and due at or before `before`. An erasure's
/// own rows are due when written, so this is their age, as before scheduled deletions existed.
pub(crate) async fn stale_requests(
    tx: &mut TenantTx,
    before: Timestamp,
) -> Result<Vec<Uuid>, DbError> {
    const STALE: &str = "SELECT DISTINCT erasure_request_id FROM object_deletions
WHERE /*tenant*/organization_id = $1 AND erasure_request_id IS NOT NULL
  AND GREATEST(created_at, due_at) <= to_timestamp($2::float8 / 1000000)
ORDER BY erasure_request_id";
    Ok(sqlx::query_scalar(&tenant_sql(STALE))
        .bind(tx.organization_id().as_uuid())
        .bind(micros(before))
        .fetch_all(tx.conn())
        .await?)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn the_first_failure_waits_a_minute_and_the_wait_doubles() {
        assert_eq!(retry_delay(1), SignedDuration::from_mins(1));
        assert_eq!(retry_delay(2), SignedDuration::from_mins(2));
        assert_eq!(retry_delay(3), SignedDuration::from_mins(4));
        assert_eq!(retry_delay(7), MAX_RETRY_DELAY);
    }

    proptest! {
        #[test]
        fn the_wait_never_shrinks_and_stays_within_its_bounds(attempts in any::<i32>()) {
            let delay = retry_delay(attempts);
            prop_assert!(delay >= FIRST_RETRY_DELAY);
            prop_assert!(delay <= MAX_RETRY_DELAY);
            prop_assert!(retry_delay(attempts.saturating_add(1)) >= delay);
        }
    }
}
