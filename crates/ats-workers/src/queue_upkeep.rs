//! Upkeep of the job queue: a task whose worker is gone and that has no attempts left is
//! marked failed, and finished tasks past their time to live are deleted.
//!
//! The queue's tables are fleet-wide and hold no tenant data but IDs, so nothing here is scoped to
//! an organization.

use sqlx::PgPool;
use underway::{Job, To};
use uuid::Uuid;

use crate::WorkerError;

/// The job that keeps the queue's tables in order.
pub const QUEUE_UPKEEP_JOB: &str = "queue.upkeep";

/// Every five minutes. A stalled task holds its concurrency key until the next run.
pub const QUEUE_UPKEEP_SCHEDULE: &str = "45 */5 * * * *[UTC]";

/// The most tasks one statement, and so one transaction, changes.
pub const BATCH: u32 = 1_000;

/// Input of [`QUEUE_UPKEEP_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UpkeepQueue {}

/// The [`QUEUE_UPKEEP_JOB`] job: [`fail_stalled`], then [`delete_finished`].
pub type QueueUpkeepJob = Job<UpkeepQueue, ()>;

/// A stale heartbeat alone does not prove the worker dead: it beats once per interval, and a beat
/// can be late or fail. So the statement also takes the advisory lock the worker holds while it
/// runs the task (the key of `vendor/underway`'s `try_acquire_lock`), which is free only when the
/// worker or its connection is gone. The lock is tried on candidates only, and the limit counts
/// those it was taken for, so a live task never takes a dead one's place. The attempts are counted
/// as the dequeue counts them.
const FAIL_STALLED: &str = "\
WITH candidates AS MATERIALIZED (
    SELECT task_queue_name, id, concurrency_key FROM underway.task t
    WHERE state = 'in_progress'
      AND last_heartbeat_at < now() - heartbeat
      AND (retry_policy).max_attempts <= (
          SELECT count(*) FROM underway.task_attempt a
          WHERE a.task_queue_name = t.task_queue_name AND a.task_id = t.id)
    FOR UPDATE SKIP LOCKED
), stalled AS MATERIALIZED (
    SELECT task_queue_name, id FROM candidates
    WHERE pg_try_advisory_xact_lock(hashtext(coalesce(concurrency_key, id::text)))
    LIMIT $1
), attempts AS (
    UPDATE underway.task_attempt a
    SET state = 'failed', updated_at = now(), completed_at = now()
    FROM stalled s
    WHERE a.task_queue_name = s.task_queue_name AND a.task_id = s.id AND a.state = 'in_progress'
)
UPDATE underway.task t
SET state = 'failed', updated_at = now(), completed_at = now()
FROM stalled s
WHERE t.task_queue_name = s.task_queue_name AND t.id = s.id
RETURNING t.task_queue_name, t.id";

/// The newest task of each queue that has a schedule.
const NEWEST_SCHEDULED: &str = "\
SELECT DISTINCT ON (task_queue_name) id FROM underway.task
WHERE task_queue_name IN (SELECT task_queue_name FROM underway.task_schedule)
ORDER BY task_queue_name, created_at DESC";

/// `SKIP LOCKED` keeps two processes on different rows. The attempts go with their task through
/// the foreign key.
const DELETE_FINISHED: &str = "\
WITH finished AS (
    SELECT task_queue_name, id FROM underway.task
    WHERE state IN ('succeeded', 'cancelled', 'failed')
      AND created_at + ttl < now()
      AND id <> ALL($1)
    LIMIT $2
    FOR UPDATE SKIP LOCKED
)
DELETE FROM underway.task t USING finished f
WHERE t.task_queue_name = f.task_queue_name AND t.id = f.id";

/// Marks every stalled task without attempts left, and its open attempt, failed, at most `batch`
/// in one transaction, and logs each. Returns how many.
pub async fn fail_stalled(pool: &PgPool, batch: u32) -> Result<u64, sqlx::Error> {
    let mut total = 0;
    loop {
        let failed: Vec<(String, Uuid)> = sqlx::query_as(FAIL_STALLED)
            .bind(i64::from(batch))
            .fetch_all(pool)
            .await?;
        for (queue, task) in &failed {
            tracing::error!(
                queue,
                task = %task,
                "a job stalled with no attempts left and is marked failed"
            );
        }
        total += failed.len() as u64;
        if failed.len() < batch as usize {
            return Ok(total);
        }
    }
}

/// Deletes the finished tasks past their time to live, with their attempts, at most `batch` in one
/// transaction. The newest task of a queue with a schedule stays: its scheduler reads it to know
/// the last enqueue. Returns how many tasks were deleted.
pub async fn delete_finished(pool: &PgPool, batch: u32) -> Result<u64, sqlx::Error> {
    // Read once, not for every batch: a task enqueued later only makes one of these no longer the
    // newest, which the next run deletes.
    let newest: Vec<Uuid> = sqlx::query_scalar(NEWEST_SCHEDULED).fetch_all(pool).await?;
    let mut total = 0;
    loop {
        let deleted = sqlx::query(DELETE_FINISHED)
            .bind(&newest)
            .bind(i64::from(batch))
            .execute(pool)
            .await?
            .rows_affected();
        total += deleted;
        if deleted < u64::from(batch) {
            return Ok(total);
        }
    }
}

/// Builds [`QUEUE_UPKEEP_JOB`] on `pool`.
pub async fn queue_upkeep_job(pool: PgPool) -> Result<QueueUpkeepJob, WorkerError> {
    let upkeep_pool = pool.clone();
    Ok(Job::builder()
        .step(move |_cx, UpkeepQueue {}| {
            let pool = upkeep_pool.clone();
            async move {
                upkeep(&pool).await.map_err(|_| {
                    underway::task::Error::Retryable("job queue upkeep failed".to_owned())
                })?;
                To::done()
            }
        })
        .name(QUEUE_UPKEEP_JOB)
        .pool(pool)
        .build()
        .await?)
}

/// One run of the job. A role without the `DELETE` grant, as after an upgrade whose grants were
/// not run again, is logged and does not fail the run.
async fn upkeep(pool: &PgPool) -> Result<(), sqlx::Error> {
    fail_stalled(pool, BATCH).await?;
    match delete_finished(pool, BATCH).await {
        Err(err) if lacks_privilege(&err) => {
            tracing::warn!(
                "finished jobs were not deleted: the database role needs DELETE on underway.task"
            );
            Ok(())
        }
        result => result.map(|_| ()),
    }
}

/// SQLSTATE `insufficient_privilege`.
fn lacks_privilege(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .and_then(|err| err.code())
        .is_some_and(|code| code == "42501")
}
