//! PostgreSQL pool and the embedded migration runner.

use std::collections::BTreeSet;

use sqlx::PgPool;
use sqlx::migrate::{Migrate, MigrateError, Migrator};
use sqlx::postgres::PgPoolOptions;

use crate::config::DatabaseSettings;
use crate::safe_cause::SafeCause;

/// The SQL files in `migrations/`, embedded in the binary at compile time.
pub static MIGRATOR: Migrator = sqlx::migrate!("../../migrations");

/// SQLSTATE `lock_not_available`: PostgreSQL's answer when `lock_timeout` passes.
pub const LOCK_NOT_AVAILABLE: &str = "55P03";
/// SQLSTATE of a statement that passed its `statement_timeout`.
pub const QUERY_CANCELED: &str = "57014";

/// Database failures. `Display` never includes driver text, host names, or credentials; the
/// driver error stays reachable through `source()` for the server log.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    /// The database cannot be reached within the acquire timeout.
    #[error("the database is unavailable")]
    Unavailable(#[source] sqlx::Error),
    /// A migration failed. Its transaction was rolled back.
    #[error("migration {version} failed")]
    Migration {
        version: i64,
        #[source]
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },
    /// The database has an applied migration that differs from (or is missing in) the embedded set.
    #[error("applied migration {version} does not match the embedded migrations")]
    Diverged { version: i64 },
    /// The database has an applied migration that this build does not embed: a newer version has
    /// updated it, and an older build would ignore the rules that update brought.
    #[error(
        "the database has migration {version}, which this version of Veytor does not know, so a \
         newer version has updated it; start that version, or restore the backup taken before \
         the update"
    )]
    NewerDatabase { version: i64 },
    /// A job queue index exists and is not valid, so no lookup uses it. It is not dropped or
    /// rebuilt here: another session may still be building it.
    #[error(
        "the job queue index underway.{name} is not valid: its build failed or has not finished. \
         When no session is building it, run `DROP INDEX CONCURRENTLY underway.{name};`, then \
         `CREATE INDEX CONCURRENTLY {definition};`, and start the upgrade again"
    )]
    InvalidQueueIndex {
        name: &'static str,
        definition: &'static str,
    },
    /// A statement passed the transaction budget a portal transaction set (SQLSTATE `57014`).
    /// The transaction is rolled back and wrote nothing; the request may be retried.
    #[error("the transaction budget was exceeded")]
    BudgetExceeded,
    /// A lock was not granted within the transaction's `lock_timeout` (SQLSTATE `55P03`). The
    /// transaction is rolled back and wrote nothing; the request may be retried (ADR 0007 §1).
    #[error("a lock was not granted in time")]
    LockTimeout,
    /// Any other database failure.
    #[error("a database operation failed")]
    Query(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl DbError {
    /// Whether this is the fault of no single row: the database is out of reach or ends the
    /// session (SQLSTATE classes `08` and `57P`), it ran out of a resource such as disk, memory
    /// or connections (class `53`), or a lock or the time ran out.
    pub fn is_no_single_rows_fault(&self) -> bool {
        matches!(
            self,
            Self::Unavailable(_) | Self::LockTimeout | Self::BudgetExceeded
        ) || SafeCause::of(self).sqlstate.is_some_and(|code| {
            ["08", "53", "57P"]
                .iter()
                .any(|class| code.starts_with(class))
        })
    }
}

impl From<sqlx::Error> for DbError {
    fn from(err: sqlx::Error) -> Self {
        match err {
            sqlx::Error::Io(_)
            | sqlx::Error::Tls(_)
            | sqlx::Error::PoolTimedOut
            | sqlx::Error::PoolClosed
            | sqlx::Error::WorkerCrashed => Self::Unavailable(err),
            // The job queue's migrator reports through `sqlx::Error`.
            sqlx::Error::Migrate(migrate) => (*migrate).into(),
            sqlx::Error::Database(ref db) if db.code().as_deref() == Some(LOCK_NOT_AVAILABLE) => {
                Self::LockTimeout
            }
            sqlx::Error::Database(ref db) if db.code().as_deref() == Some(QUERY_CANCELED) => {
                Self::BudgetExceeded
            }
            other => Self::Query(Box::new(other)),
        }
    }
}

impl From<MigrateError> for DbError {
    fn from(err: MigrateError) -> Self {
        match err {
            MigrateError::VersionMismatch(version) | MigrateError::VersionMissing(version) => {
                Self::Diverged { version }
            }
            MigrateError::Dirty(version) => Self::Migration {
                version,
                source: None,
            },
            MigrateError::ExecuteMigration(source, version) => Self::Migration {
                version,
                source: Some(Box::new(source)),
            },
            MigrateError::Execute(source) => source.into(),
            other => Self::Query(Box::new(other)),
        }
    }
}

/// What one [`migrate`] call did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// Versions of `migrations/` this runner applied, in order. Empty when another runner
    /// already applied them. The job queue's own migrations are not listed.
    pub applied: Vec<i64>,
}

/// Creates the pool and opens one connection to prove the database is reachable.
/// Does not run migrations.
pub async fn connect(settings: &DatabaseSettings) -> Result<PgPool, DbError> {
    pool_options(settings)
        .connect_with(settings.connect_options.expose().clone())
        .await
        .map_err(DbError::Unavailable)
}

/// Creates the pool without connecting. Connections open on first use.
pub fn connect_lazy(settings: &DatabaseSettings) -> PgPool {
    pool_options(settings).connect_lazy_with(settings.connect_options.expose().clone())
}

fn pool_options(settings: &DatabaseSettings) -> PgPoolOptions {
    PgPoolOptions::new()
        .max_connections(settings.max_connections)
        .acquire_timeout(settings.acquire_timeout)
}

/// Embedded migration versions, in the order they are applied.
pub fn embedded_versions() -> impl Iterator<Item = i64> {
    MIGRATOR
        .iter()
        .filter(|m| m.migration_type.is_up_migration())
        .map(|m| m.version)
}

/// The newest embedded migration version.
pub fn latest_embedded_version() -> i64 {
    embedded_versions().max().unwrap_or_default()
}

/// The newest successfully applied migration version, or `None` on a database that was never
/// migrated.
pub async fn latest_applied_version(pool: &PgPool) -> Result<Option<i64>, DbError> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(pool)
        .await?;
    if !exists {
        return Ok(None);
    }
    Ok(
        sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations WHERE success")
            .fetch_one(pool)
            .await?,
    )
}

/// The oldest embedded migration that is not successfully applied, or `None` when all are.
///
/// The newest applied version alone does not answer this: a migration can be merged with a
/// version that sorts before ones a database already applied.
pub async fn first_unapplied_version(pool: &PgPool) -> Result<Option<i64>, DbError> {
    if latest_applied_version(pool).await?.is_none() {
        return Ok(embedded_versions().next());
    }
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
            .fetch_all(pool)
            .await?;
    let applied: BTreeSet<i64> = applied.into_iter().collect();
    Ok(embedded_versions().find(|version| !applied.contains(version)))
}

/// The oldest successfully applied migration that is not embedded, or `None` when there is none,
/// also on a database that was never migrated. Read-only, so it runs before [`migrate`] and as a
/// role that cannot create anything.
pub async fn first_unknown_applied_version(pool: &PgPool) -> Result<Option<i64>, DbError> {
    let exists: bool =
        sqlx::query_scalar("SELECT to_regclass('public._sqlx_migrations') IS NOT NULL")
            .fetch_one(pool)
            .await?;
    if !exists {
        return Ok(None);
    }
    let embedded: Vec<i64> = embedded_versions().collect();
    Ok(sqlx::query_scalar(
        "SELECT min(version) FROM public._sqlx_migrations WHERE success AND version <> ALL($1)",
    )
    .bind(embedded)
    .fetch_one(pool)
    .await?)
}

/// The job queue index of the live tasks, and its definition.
macro_rules! live_index_name {
    () => {
        "veytor_task_live_idx"
    };
}
macro_rules! live_index {
    () => {
        concat!(
            live_index_name!(),
            " ON underway.task (task_queue_name, priority DESC, created_at, id) \
             WHERE state IN ('pending', 'in_progress')"
        )
    };
}

/// The job queue index of the never started tasks, and its definition.
macro_rules! unstarted_index_name {
    () => {
        "veytor_task_unstarted_key_idx"
    };
}
macro_rules! unstarted_index {
    () => {
        concat!(
            unstarted_index_name!(),
            " ON underway.task ((CASE WHEN state = 'pending' AND last_attempt_at IS NULL \
             THEN task_queue_name || ':' || split_part(concurrency_key, ':', 1) END)) \
             WHERE (CASE WHEN state = 'pending' AND last_attempt_at IS NULL \
             THEN task_queue_name || ':' || split_part(concurrency_key, ':', 1) END) IS NOT NULL"
        )
    };
}

/// Each job queue index by name, with its definition.
const QUEUE_INDEXES: [(&str, &str); 2] = [
    (live_index_name!(), live_index!()),
    (unstarted_index_name!(), unstarted_index!()),
];

/// Underway keeps finished tasks for their time to live (14 days), and none of its indexes leads
/// with the state. This one keeps the queue's reads to the live tasks, in the order of the dequeue.
/// The stage-entry producer reads it too, to reach the task it has just inserted. Created here,
/// after Underway's migrations, because `migrations/` runs before Underway creates its table. The
/// guard spares a later startup the table lock.
const QUEUE_INDEX: &str = concat!(
    "DO $$ BEGIN
       IF to_regclass('underway.",
    live_index_name!(),
    "') IS NULL THEN
         CREATE INDEX ",
    live_index!(),
    ";
       END IF;
     END $$;"
);

/// A re-score fan-out writes no child for an application whose child was never started (ADR 0011
/// section 5). This finds that child by one key of its queue and the first part of its concurrency
/// key, the application.
///
/// The state is part of the key, and a lookup compares the key alone. It then implies the predicate
/// of no other partial index, so stale statistics cannot make PostgreSQL walk the waiting tasks of
/// a queue for each application. It replaces `veytor_task_unstarted_idx`, dropped once it is valid.
const UNSTARTED_INDEX: &str = concat!(
    "DO $$ BEGIN
       IF to_regclass('underway.",
    unstarted_index_name!(),
    "') IS NULL THEN
         CREATE INDEX ",
    unstarted_index!(),
    ";
       END IF;
       IF to_regclass('underway.veytor_task_unstarted_idx') IS NOT NULL
          AND (SELECT indisvalid FROM pg_index
               WHERE indexrelid = to_regclass('underway.",
    unstarted_index_name!(),
    "')) THEN
         DROP INDEX underway.veytor_task_unstarted_idx;
       END IF;
     END $$;"
);

/// Refuses a job queue index that is not valid. [`QUEUE_INDEXES`] are created only when absent,
/// so an invalid one would stay, and the index it replaces would go.
async fn refuse_invalid_queue_index(conn: &mut sqlx::PgConnection) -> Result<(), DbError> {
    for (name, definition) in QUEUE_INDEXES {
        let invalid: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_index
             WHERE indexrelid = to_regclass('underway.' || $1) AND NOT indisvalid)",
        )
        .bind(name)
        .fetch_one(&mut *conn)
        .await?;
        if invalid {
            return Err(DbError::InvalidQueueIndex { name, definition });
        }
    }
    Ok(())
}

/// Applies pending migrations: first `migrations/`, then the Underway job queue's migrations
/// (schema `underway`).
///
/// Safe to run from several processes at once: runners serialize on a PostgreSQL advisory lock,
/// so the second one waits for the first and then finds nothing to do. The lock lives on a
/// dedicated connection that is closed afterwards, so a failed run can never leave it held.
pub async fn migrate(pool: &PgPool) -> Result<MigrationReport, DbError> {
    let mut conn = pool.acquire().await?;
    let conn_ref = &mut *conn;
    let result = migrate_locked(conn_ref).await;
    // Closing the session also releases the advisory lock if any step above failed.
    let _ = conn.close().await;
    result
}

async fn migrate_locked(conn: &mut sqlx::PgConnection) -> Result<MigrationReport, DbError> {
    // Advisory locks are re-entrant per session: `run_direct` takes and releases the same lock
    // again, and the outer hold keeps the before/after snapshot consistent.
    conn.lock().await?;
    refuse_invalid_queue_index(conn).await?;
    conn.ensure_migrations_table().await?;
    let before = applied_set(conn).await?;
    MIGRATOR.run_direct(conn).await?;
    let after = applied_set(conn).await?;
    // Still under our lock: concurrent runners never race on `CREATE SCHEMA underway`.
    underway::run_migrations(&mut *conn).await?;
    // Underway owns this table and creates it after our application migrations. Keep the
    // dispatch time on the task itself so retries retain it and task pruning removes it.
    // Set the default separately to avoid rewriting existing tasks.
    sqlx::raw_sql(
        "DO $$ BEGIN
           IF NOT EXISTS (SELECT FROM pg_attribute WHERE attrelid = 'underway.task'::regclass
                          AND attname = 'sweep_cutoff_us' AND NOT attisdropped) THEN
             ALTER TABLE underway.task ADD COLUMN sweep_cutoff_us bigint;
             ALTER TABLE underway.task ALTER COLUMN sweep_cutoff_us SET DEFAULT
               NULLIF(current_setting('veytor.sweep_cutoff_us', true), '')::bigint;
           END IF;
         END $$;",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::raw_sql(QUEUE_INDEX).execute(&mut *conn).await?;
    sqlx::raw_sql(UNSTARTED_INDEX).execute(&mut *conn).await?;
    conn.unlock().await?;
    Ok(MigrationReport {
        applied: after.difference(&before).copied().collect(),
    })
}

async fn applied_set(conn: &mut sqlx::PgConnection) -> Result<BTreeSet<i64>, DbError> {
    Ok(conn
        .list_applied_migrations()
        .await?
        .into_iter()
        .map(|m| m.version)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_migration_enables_vector() {
        let first = MIGRATOR.iter().next().expect("at least one migration");
        assert!(
            first.sql.contains("CREATE EXTENSION IF NOT EXISTS vector"),
            "the first migration must enable pgvector"
        );
    }

    /// A database error with a given SQLSTATE, as the driver reports one.
    #[derive(Debug)]
    struct Coded(&'static str);

    impl std::fmt::Display for Coded {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "planted message for {}", self.0)
        }
    }

    impl std::error::Error for Coded {}

    impl sqlx::error::DatabaseError for Coded {
        fn message(&self) -> &str {
            "planted message"
        }

        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some(self.0.into())
        }

        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    /// A statement passed its budget (`57014`): a rollback of its own kind, never a lock timeout.
    #[test]
    fn a_canceled_statement_is_a_budget_error() {
        let err = DbError::from(sqlx::Error::Database(Box::new(Coded("57014"))));
        assert!(matches!(err, DbError::BudgetExceeded));
    }

    /// Spec §11 S8a item 13 (lock timeout mapping): SQLSTATE `55P03` converts to the lock
    /// timeout and any other SQLSTATE does not.
    #[test]
    fn only_lock_not_available_is_a_lock_timeout() {
        let convert = |code| DbError::from(sqlx::Error::Database(Box::new(Coded(code))));
        assert!(matches!(convert("55P03"), DbError::LockTimeout));
        for other in ["55P02", "55006", "40P01", "40001", "23505", "XX000"] {
            assert!(
                matches!(convert(other), DbError::Query(_)),
                "{other} is not a lock timeout"
            );
        }
        assert_eq!(
            convert("55P03").to_string(),
            "a lock was not granted in time"
        );
    }

    #[test]
    fn display_never_contains_driver_text() {
        let err = DbError::from(sqlx::Error::Protocol("host db.internal user admin".into()));
        assert_eq!(err.to_string(), "a database operation failed");
        let err = DbError::from(MigrateError::VersionMismatch(42));
        assert_eq!(
            err.to_string(),
            "applied migration 42 does not match the embedded migrations"
        );
    }
}
