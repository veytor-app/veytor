//! Legacy queue cutover, run by the migration identity while serving is closed. Serving logins
//! cannot execute these routines.

use sqlx::PgPool;
use uuid::Uuid;

use crate::db::DbError;

/// What one reconciliation pass did with the legacy tasks that were still unreconciled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutoverReport {
    /// Pending tasks whose envelope proved their identity, now canonical.
    pub promoted: u64,
    /// Running, unknown or ambiguous tasks held for explicit retirement.
    pub quarantined: u64,
}

/// Promotes verifiable pending legacy tasks and quarantines the rest. Safe to repeat.
pub async fn reconcile_legacy(pool: &PgPool, installation: Uuid) -> Result<CutoverReport, DbError> {
    let (promoted, quarantined): (i64, i64) =
        sqlx::query_as("SELECT * FROM queue_runtime.reconcile_legacy($1)")
            .bind(installation)
            .fetch_one(pool)
            .await?;
    Ok(CutoverReport {
        promoted: promoted.unsigned_abs(),
        quarantined: quarantined.unsigned_abs(),
    })
}

/// Explicitly retires one quarantined task. It never becomes eligible work.
pub async fn retire_quarantined(
    pool: &PgPool,
    installation: Uuid,
    task: Uuid,
) -> Result<(), DbError> {
    sqlx::query("SELECT queue_runtime.retire_quarantined($1, $2)")
        .bind(installation)
        .bind(task)
        .execute(pool)
        .await?;
    Ok(())
}

/// Commits completion for the installation and cutover revision. Fails while any quarantine,
/// running legacy task or unverifiable pending task remains.
pub async fn complete_cutover(
    pool: &PgPool,
    installation: Uuid,
    revision: i64,
) -> Result<(), DbError> {
    sqlx::query("SELECT queue_runtime.complete_cutover($1, $2)")
        .bind(installation)
        .bind(revision)
        .execute(pool)
        .await?;
    Ok(())
}
