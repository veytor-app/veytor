//! The queue reads of the stage-entry queue do not grow with the finished tasks, which Underway
//! keeps for their time to live. Asserted on the rows read, never on time.

use std::{sync::Arc, time::Duration};

use ats_core::ai::ManualClock;
use ats_core::db;
use ats_core::pipeline::automations::{STAGE_ENTRY_JOB, StageEntryInput, StageEntryQueue};
use ats_core::testing::TestDatabase;
use ats_workers::stage_entry::{StageEntryJob, StageEntrySettings};
use sqlx::{PgConnection, PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

const FINISHED_TASKS: i64 = 5_000;
/// The one task a statement is after, with room for its own update.
const ROWS_READ_LIMIT: i64 = 3;
/// More than the five executions after which PostgreSQL may switch a prepared statement to a
/// generic plan.
const DEQUEUES: usize = 12;

struct DequeueOnly;

impl underway::Task for DequeueOnly {
    type Input = serde_json::Value;
    type Output = ();

    async fn execute(
        &self,
        _: sqlx::Transaction<'_, sqlx::Postgres>,
        _: Self::Input,
    ) -> underway::task::Result<()> {
        Ok(())
    }
}

/// A migrated database behind a single connection, so that its statistics are this test's own.
async fn migrated() -> (TestDatabase, PgPool) {
    let database = TestDatabase::create().await;
    let setup = db::connect(&database.settings()).await.unwrap();
    db::migrate(&setup).await.unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*setup.connect_options()).clone())
        .await
        .unwrap();
    setup.close().await;
    (database, pool)
}

async fn stage_entry_job(pool: &PgPool) -> StageEntryJob {
    StageEntryJob::build(
        pool.clone(),
        StageEntrySettings {
            assessments: None,
            keys: ats_core::testing::digest_keys(),
            sender: None,
            clock: Arc::new(ManualClock::new("2026-01-01T00:00:00Z".parse().unwrap())),
            public_origin: None,
            lock_timeout: Duration::from_secs(1),
            send_deadline: Duration::from_secs(30),
        },
    )
    .await
    .unwrap()
}

async fn seed_finished_tasks(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO underway.task (id, task_queue_name, input, state, completed_at, created_at)
         SELECT gen_random_uuid(), $1, jsonb_build_object('step_input', jsonb_build_object(
                    'organization_id', gen_random_uuid(), 'transition_id', gen_random_uuid())),
                'succeeded', now(), now() - interval '1 day'
         FROM generate_series(1, $2)",
    )
    .bind(STAGE_ENTRY_JOB)
    .bind(FINISHED_TASKS)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE underway.task")
        .execute(pool)
        .await
        .unwrap();
}

/// Rows of `underway.task` read by the open transaction of `connection`.
async fn rows_read_in_transaction(connection: &mut PgConnection) -> i64 {
    sqlx::query_scalar(
        "SELECT (seq_tup_read + COALESCE(idx_tup_fetch, 0))::bigint
         FROM pg_stat_xact_user_tables WHERE relid = 'underway.task'::regclass",
    )
    .fetch_one(connection)
    .await
    .unwrap()
}

/// Rows of `underway.task` read by committed transactions of the pool's one connection.
async fn rows_read(pool: &PgPool) -> i64 {
    sqlx::query("SELECT pg_stat_force_next_flush()")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query_scalar(
        "SELECT (seq_tup_read + COALESCE(idx_tup_fetch, 0))::bigint
         FROM pg_stat_user_tables WHERE relid = 'underway.task'::regclass",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn enqueue_one(pool: &PgPool, job: &StageEntryJob) -> i64 {
    let input = StageEntryInput {
        organization_id: Uuid::new_v4(),
        transition_id: Uuid::new_v4(),
    };
    let mut transaction = pool.begin().await.unwrap();
    let before = rows_read_in_transaction(&mut transaction).await;
    job.enqueue(&mut transaction, &input).await.unwrap();
    let read = rows_read_in_transaction(&mut transaction).await - before;
    transaction.commit().await.unwrap();
    read
}

#[tokio::test]
async fn enqueue_and_dequeue_do_not_read_the_finished_tasks() {
    let (_database, pool) = migrated().await;
    let job = stage_entry_job(&pool).await;
    seed_finished_tasks(&pool).await;

    // A backlog of pending tasks, which neither statement may read through either.
    for _ in 0..DEQUEUES {
        let read = enqueue_one(&pool, &job).await;
        assert!(read <= ROWS_READ_LIMIT, "the enqueue read {read} tasks");
    }

    let queue = underway::Queue::<DequeueOnly>::builder()
        .name(STAGE_ENTRY_JOB)
        .pool(pool.clone())
        .build()
        .await
        .unwrap();
    for _ in 0..DEQUEUES {
        let before = rows_read(&pool).await;
        queue.dequeue().await.unwrap().expect("a pending task");
        let read = rows_read(&pool).await - before;
        assert!(read <= ROWS_READ_LIMIT, "a dequeue read {read} tasks");
        sqlx::query("UPDATE underway.task SET state = 'succeeded' WHERE state = 'in_progress'")
            .execute(&pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn migrating_an_existing_database_creates_the_queue_index() {
    let (_database, pool) = migrated().await;
    sqlx::query("DROP INDEX underway.veytor_task_live_idx")
        .execute(&pool)
        .await
        .unwrap();

    db::migrate(&pool).await.unwrap();
    // A second run finds nothing to do.
    db::migrate(&pool).await.unwrap();

    let exists: bool =
        sqlx::query_scalar("SELECT to_regclass('underway.veytor_task_live_idx') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(exists);
}

#[tokio::test]
async fn migrating_an_existing_database_replaces_the_unstarted_child_index() {
    let (_database, pool) = migrated().await;
    // The index of the version before.
    sqlx::raw_sql(
        "DROP INDEX underway.veytor_task_unstarted_key_idx;
         CREATE INDEX veytor_task_unstarted_idx
           ON underway.task (task_queue_name, split_part(concurrency_key, ':', 1))
           WHERE state = 'pending' AND last_attempt_at IS NULL AND concurrency_key IS NOT NULL;",
    )
    .execute(&pool)
    .await
    .unwrap();

    db::migrate(&pool).await.unwrap();
    // A second run finds nothing to do.
    db::migrate(&pool).await.unwrap();

    let (new, old): (bool, bool) = sqlx::query_as(
        "SELECT to_regclass('underway.veytor_task_unstarted_key_idx') IS NOT NULL,
                to_regclass('underway.veytor_task_unstarted_idx') IS NOT NULL",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(new, "the new index exists");
    assert!(!old, "the old index is gone");
}

/// Leaves `definition` behind as PostgreSQL does after a concurrent build that failed: the build
/// gives up waiting for an open write of the queue.
async fn fail_concurrent_build(pool: &PgPool, definition: &str) {
    let mut writer = pool.begin().await.unwrap();
    sqlx::query("UPDATE underway.task SET priority = priority")
        .execute(&mut *writer)
        .await
        .unwrap();
    let mut builder = pool.acquire().await.unwrap().detach();
    sqlx::query("SET lock_timeout = '100ms'")
        .execute(&mut builder)
        .await
        .unwrap();
    let failed = sqlx::raw_sql(definition)
        .execute(&mut builder)
        .await
        .unwrap_err();
    assert_eq!(
        failed.as_database_error().and_then(|error| error.code()),
        Some(db::LOCK_NOT_AVAILABLE.into()),
        "{failed}"
    );
    writer.rollback().await.unwrap();
}

/// A database with the queue indexes of the version before and `name` invalid, with one
/// migration of `migrations/` still to apply. `migrate` must stop and change nothing.
async fn migrate_refuses_the_invalid_index(name: &str, definition: &str) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    sqlx::raw_sql(&format!(
        "DROP INDEX underway.{name};
         CREATE INDEX IF NOT EXISTS veytor_task_unstarted_idx
           ON underway.task (task_queue_name, split_part(concurrency_key, ':', 1))
           WHERE state = 'pending' AND last_attempt_at IS NULL AND concurrency_key IS NOT NULL;"
    ))
    .execute(&pool)
    .await
    .unwrap();
    fail_concurrent_build(&pool, definition).await;
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = $1")
        .bind(db::latest_embedded_version())
        .execute(&pool)
        .await
        .unwrap();

    let error = db::migrate(&pool).await.unwrap_err();

    let message = error.to_string();
    for expected in [
        format!("underway.{name} is not valid"),
        "failed or has not finished".to_owned(),
        format!("DROP INDEX CONCURRENTLY underway.{name};"),
        format!("CREATE INDEX CONCURRENTLY {name} ON underway.task"),
    ] {
        assert!(message.contains(&expected), "{message}");
    }
    assert_eq!(
        db::first_unapplied_version(&pool).await.unwrap(),
        Some(db::latest_embedded_version()),
        "no migration is applied"
    );
    let (old, valid): (bool, Option<bool>) = sqlx::query_as(
        "SELECT to_regclass('underway.veytor_task_unstarted_idx') IS NOT NULL,
                (SELECT indisvalid FROM pg_index
                 WHERE indexrelid = to_regclass('underway.' || $1))",
    )
    .bind(name)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(old, "the old index stays");
    assert_eq!(valid, Some(false), "the invalid index stays as it was");

    // The statements of the error repair it.
    let statements: Vec<&str> = message.split('`').skip(1).step_by(2).collect();
    for statement in statements {
        sqlx::raw_sql(statement).execute(&pool).await.unwrap();
    }
    sqlx::query(
        "SELECT indisvalid FROM pg_index WHERE indexrelid = to_regclass('underway.' || $1)
           AND indisvalid",
    )
    .bind(name)
    .fetch_one(&pool)
    .await
    .expect("a valid index");
}

#[tokio::test]
async fn migrating_refuses_an_invalid_queue_index() {
    migrate_refuses_the_invalid_index(
        "veytor_task_live_idx",
        "CREATE INDEX CONCURRENTLY veytor_task_live_idx
           ON underway.task (task_queue_name, priority DESC, created_at, id)
           WHERE state IN ('pending', 'in_progress')",
    )
    .await;
}

#[tokio::test]
async fn migrating_refuses_an_invalid_unstarted_child_index_and_keeps_the_old_one() {
    migrate_refuses_the_invalid_index(
        "veytor_task_unstarted_key_idx",
        "CREATE INDEX CONCURRENTLY veytor_task_unstarted_key_idx
           ON underway.task ((CASE WHEN state = 'pending' AND last_attempt_at IS NULL
                 THEN task_queue_name || ':' || split_part(concurrency_key, ':', 1) END))
           WHERE (CASE WHEN state = 'pending' AND last_attempt_at IS NULL
                 THEN task_queue_name || ':' || split_part(concurrency_key, ':', 1) END) IS NOT NULL",
    )
    .await;
}
