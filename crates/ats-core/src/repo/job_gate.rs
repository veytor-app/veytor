//! The job gate (ADR 0005 §1): a transaction-scoped advisory lock per job that stands in front
//! of the job row. PostgreSQL lets a new `FOR SHARE` pass a writer that already waits for the
//! row, so a stream of background scoring transactions could hold a writer up without end.
//! Advisory locks are granted in the order of the queue, so a shared request that comes after a
//! waiting writer waits behind it.
//!
//! Writers of the job row take the gate exclusive and background scoring work takes it shared,
//! each in its own statement directly before the row lock. A transaction that holds it shared
//! never asks for it exclusive: two of them would wait for each other. The gate replaces no row
//! lock.

use sha2::{Digest, Sha256};
use sqlx::PgConnection;

use crate::db::DbError;
use crate::ids::JobId;

/// The first eight bytes of SHA-256 over the domain prefix, a zero byte and the job's ID, as a
/// big-endian `i64`. Two jobs that share a key would only wait for each other.
fn key(job: JobId) -> i64 {
    let mut hasher = Sha256::new();
    hasher.update(b"veytor.job-gate.v1\0");
    hasher.update(job.as_uuid().as_bytes());
    let digest = hasher.finalize();
    i64::from_be_bytes(digest[..8].try_into().expect("eight bytes"))
}

/// The writer's form, for a transaction that locks the job row `FOR UPDATE` or
/// `FOR NO KEY UPDATE`.
pub(crate) async fn lock(conn: &mut PgConnection, job: JobId) -> Result<(), DbError> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(key(job))
        .execute(conn)
        .await?;
    Ok(())
}

/// The scoring form, for a background transaction that locks the job row `FOR SHARE`.
pub(crate) async fn share(conn: &mut PgConnection, job: JobId) -> Result<(), DbError> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(key(job))
        .execute(conn)
        .await?;
    Ok(())
}
