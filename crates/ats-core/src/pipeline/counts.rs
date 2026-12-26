//! The fold of the board's stored stage counts (ADR 0008 §6, spec §7.9 rule 4).
//!
//! Triggers on `applications` write one row per changed stage in the transaction of the change.
//! The fold replaces a job's rows by one per stage. It is the only code that writes the table: a
//! source test fails on any other.

use sqlx::PgPool;
use uuid::Uuid;

use crate::config::DatabaseSettings;
use crate::db::DbError;
use crate::portal::set_lock_timeout;
use crate::tenancy::SystemTx;

/// The jobs one run folds at most; the rest wait for the next run.
const JOBS_PER_RUN: i64 = 1000;

// The jobs with new rows, those with the most first.
const PENDING: &str = "SELECT organization_id, business_unit_id, job_id
     FROM pipeline_stage_count_entries
     WHERE NOT folded
     GROUP BY organization_id, business_unit_id, job_id
     ORDER BY count(*) DESC, job_id
     LIMIT $1";

// One statement, so a reader sees either the old rows or the new ones. A row that another fold
// holds is left to it: a row is consumed by exactly one fold.
const FOLD: &str = "WITH taken AS (
         DELETE FROM pipeline_stage_count_entries
         WHERE id IN (
             SELECT id FROM pipeline_stage_count_entries
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
             FOR UPDATE SKIP LOCKED
         )
         RETURNING organization_id, business_unit_id, job_id, stage_id, delta
     )
     INSERT INTO pipeline_stage_count_entries
         (organization_id, business_unit_id, job_id, stage_id, delta, folded)
     SELECT organization_id, business_unit_id, job_id, stage_id, sum(delta)::bigint, true
     FROM taken
     GROUP BY organization_id, business_unit_id, job_id, stage_id
     HAVING sum(delta) <> 0";

/// The number of job stages whose stored count differs from a recount of `applications`: 0 when
/// the counts are exact. One statement, so both sides read one snapshot. It reads what the
/// caller's transaction may see; the volume run and the tests use it in system scope.
pub const RECOUNT_DIFFERENCES: &str = "SELECT count(*) FROM (
         SELECT organization_id, business_unit_id, job_id, current_stage_id AS stage_id,
                count(*) AS applications
         FROM applications
         GROUP BY organization_id, business_unit_id, job_id, current_stage_id
     ) recounted
     FULL JOIN (
         SELECT organization_id, business_unit_id, job_id, stage_id, sum(delta) AS stored
         FROM pipeline_stage_count_entries
         GROUP BY organization_id, business_unit_id, job_id, stage_id
     ) counted USING (organization_id, business_unit_id, job_id, stage_id)
     WHERE coalesce(recounted.applications, 0) <> coalesce(counted.stored, 0)";

/// System scope: folds the stored count changes of at most 1,000 jobs, one transaction per job.
/// Returns how many jobs it folded. The counts are exact with or without it; only the board's
/// read gets slower while it does not run.
///
/// # Errors
///
/// A job that fails, or waits too long for a lock, keeps its rows and does not stop the others:
/// the run returns the last such failure at its end. An unreachable database ends it at once.
pub async fn fold(pool: &PgPool) -> Result<u64, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let jobs: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(PENDING)
        .bind(JOBS_PER_RUN)
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;

    let (mut folded, mut failure) = (0, None);
    for (organization, unit, job) in jobs {
        match fold_job(pool, organization, unit, job).await {
            Ok(()) => folded += 1,
            Err(error @ DbError::Unavailable(_)) => return Err(error),
            Err(error) => {
                tracing::error!(
                    %organization,
                    %job,
                    %error,
                    "folding the stage counts of a job failed"
                );
                failure = Some(error);
            }
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(folded),
    }
}

/// Folds one job in a transaction of its own, which waits only so long for any lock.
async fn fold_job(pool: &PgPool, organization: Uuid, unit: Uuid, job: Uuid) -> Result<(), DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let wait = DatabaseSettings::DEFAULT_LOCK_TIMEOUT.as_millis();
    set_lock_timeout(tx.conn(), &format!("{wait}ms")).await?;
    sqlx::query(FOLD)
        .bind(organization)
        .bind(unit)
        .bind(job)
        .execute(tx.conn())
        .await?;
    tx.commit().await
}
