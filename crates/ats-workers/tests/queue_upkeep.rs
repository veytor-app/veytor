//! The upkeep of the job queue on a real PostgreSQL 17: which finished tasks are deleted, and which
//! stalled tasks are marked failed.

use ats_core::db;
use ats_core::testing::TestDatabase;
use ats_workers::queue_upkeep::{delete_finished, fail_stalled};
use jiff::{Timestamp, ToSpan, tz::TimeZone};
use sqlx::PgPool;
use underway::{Job, To};
use uuid::Uuid;

const QUEUE: &str = "test.upkeep";

/// A migrated database with the queue [`QUEUE`].
async fn database() -> (TestDatabase, PgPool) {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    sqlx::query("INSERT INTO underway.task_queue (name) VALUES ($1)")
        .bind(QUEUE)
        .execute(&pool)
        .await
        .expect("register the queue");
    (db, pool)
}

/// A task created `age_days` ago with a time to live of 14 days.
async fn task(pool: &PgPool, state: &str, age_days: i32) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO underway.task (id, task_queue_name, input, state, created_at)
         VALUES ($1, $2, 'null', $3::underway.task_state, now() - make_interval(days => $4))",
    )
    .bind(id)
    .bind(QUEUE)
    .bind(state)
    .bind(age_days)
    .execute(pool)
    .await
    .expect("insert a task");
    id
}

async fn attempt(pool: &PgPool, task: Uuid, number: i32, state: &str) {
    sqlx::query(
        "INSERT INTO underway.task_attempt (task_id, task_queue_name, state, attempt_number)
         VALUES ($1, $2, $3::underway.task_state, $4)",
    )
    .bind(task)
    .bind(QUEUE)
    .bind(state)
    .bind(number)
    .execute(pool)
    .await
    .expect("insert an attempt");
}

async fn remaining(pool: &PgPool) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM underway.task ORDER BY id")
        .fetch_all(pool)
        .await
        .expect("read the tasks")
}

fn sorted(mut ids: Vec<Uuid>) -> Vec<Uuid> {
    ids.sort();
    ids
}

#[tokio::test]
async fn only_finished_tasks_past_their_time_to_live_are_deleted_with_their_attempts() {
    let (_db, pool) = database().await;
    for state in ["succeeded", "cancelled", "failed"] {
        let gone = task(&pool, state, 15).await;
        attempt(&pool, gone, 1, state).await;
    }
    let mut kept = Vec::new();
    for state in ["succeeded", "cancelled", "failed"] {
        kept.push(task(&pool, state, 13).await);
    }
    kept.push(task(&pool, "pending", 15).await);
    let running = task(&pool, "in_progress", 15).await;
    attempt(&pool, running, 1, "in_progress").await;
    kept.push(running);

    assert_eq!(delete_finished(&pool, 100).await.expect("cleanup"), 3);
    assert_eq!(remaining(&pool).await, sorted(kept));
    let attempts: Vec<Uuid> = sqlx::query_scalar("SELECT task_id FROM underway.task_attempt")
        .fetch_all(&pool)
        .await
        .expect("read the attempts");
    assert_eq!(attempts, [running]);
}

#[tokio::test]
async fn the_newest_task_of_a_scheduled_queue_stays_and_its_missed_tick_is_still_seen() {
    let (_db, pool) = database().await;
    let job = Job::<(), ()>::builder()
        .step(|_cx, ()| async move { To::done() })
        .name("test.scheduled")
        .pool(pool.clone())
        .build()
        .await
        .expect("build the job");
    // Daily, half a day from now, so no tick fires while the test runs.
    let hour = Timestamp::now()
        .checked_add(12.hours())
        .expect("time")
        .to_zoned(TimeZone::UTC)
        .hour();
    let schedule = format!("0 0 {hour} * * *[UTC]");
    job.schedule(&schedule.parse().expect("schedule"), &())
        .await
        .expect("record the schedule");
    job.enqueue(&()).await.expect("enqueue");
    job.enqueue(&()).await.expect("enqueue");
    sqlx::query(
        "UPDATE underway.task SET state = 'succeeded',
             created_at = created_at - interval '30 days'
         WHERE task_queue_name = 'test.scheduled'",
    )
    .execute(&pool)
    .await
    .expect("finish and age the tasks");
    let newest: Uuid = sqlx::query_scalar(
        "SELECT id FROM underway.task WHERE task_queue_name = 'test.scheduled'
         ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .expect("the newest task");

    assert_eq!(delete_finished(&pool, 100).await.expect("cleanup"), 1);
    assert_eq!(remaining(&pool).await, [newest]);

    // A scheduler told to stop before it runs does what a run does on its start, then ends.
    let scheduler = job.scheduler();
    scheduler.shutdown();
    scheduler.run().await.expect("scheduler run");
    assert_eq!(
        remaining(&pool).await.len(),
        2,
        "the missed ticks were seen"
    );
}

#[tokio::test]
async fn a_backlog_is_removed_in_bounded_transactions_by_two_processes_at_once() {
    let (_db, pool) = database().await;
    sqlx::raw_sql(
        "CREATE TABLE public.test_deleted (transaction bigint NOT NULL, tasks bigint NOT NULL);
         CREATE FUNCTION public.test_record() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           INSERT INTO public.test_deleted SELECT txid_current(), count(*) FROM old_tasks;
           RETURN NULL;
         END $$;
         CREATE TRIGGER test_record AFTER DELETE ON underway.task
           REFERENCING OLD TABLE AS old_tasks
           FOR EACH STATEMENT EXECUTE FUNCTION public.test_record();",
    )
    .execute(&pool)
    .await
    .expect("record the deletions");
    sqlx::query(
        "INSERT INTO underway.task (id, task_queue_name, input, state, created_at)
         SELECT gen_random_uuid(), $1, 'null', 'succeeded', now() - interval '15 days'
         FROM generate_series(1, 1050)",
    )
    .bind(QUEUE)
    .execute(&pool)
    .await
    .expect("insert the backlog");

    let (first, second) = tokio::join!(delete_finished(&pool, 100), delete_finished(&pool, 100));

    assert_eq!(first.expect("first") + second.expect("second"), 1050);
    assert!(remaining(&pool).await.is_empty());
    let (transactions, largest): (i64, i64) = sqlx::query_as(
        "SELECT count(DISTINCT transaction), max(tasks)::bigint FROM public.test_deleted",
    )
    .fetch_one(&pool)
    .await
    .expect("read the record");
    assert!(transactions >= 11, "{transactions}");
    assert!(largest <= 100, "{largest}");
}

/// An `in_progress` task under `key` that allows two attempts and has made `attempts`, whose last
/// heartbeat was `silent_seconds` ago against an interval of 30 seconds.
async fn running_task(pool: &PgPool, key: &str, attempts: i32, silent_seconds: i32) -> Uuid {
    let id = task(pool, "in_progress", 0).await;
    sqlx::query(
        "UPDATE underway.task SET concurrency_key = $2, retry_policy.max_attempts = 2,
             last_heartbeat_at = now() - make_interval(secs => $3)
         WHERE id = $1",
    )
    .bind(id)
    .bind(key)
    .bind(silent_seconds)
    .execute(pool)
    .await
    .expect("set up the running task");
    for number in 1..=attempts {
        let state = if number == attempts {
            "in_progress"
        } else {
            "failed"
        };
        attempt(pool, id, number, state).await;
    }
    id
}

/// The state of a task, and of its attempts in order.
async fn states(pool: &PgPool, id: Uuid) -> (String, Vec<String>) {
    sqlx::query_as(
        "SELECT state::text, ARRAY(SELECT a.state::text FROM underway.task_attempt a
             WHERE a.task_id = t.id ORDER BY a.attempt_number)
         FROM underway.task t WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("read the task")
}

#[tokio::test]
async fn a_stalled_task_without_attempts_left_fails_and_frees_its_concurrency_key() {
    let (_db, pool) = database().await;
    let exhausted = running_task(&pool, "exhausted", 2, 60).await;
    let also_exhausted = running_task(&pool, "also-exhausted", 2, 60).await;
    let alive = running_task(&pool, "alive", 2, 1).await;
    let retried = running_task(&pool, "retried", 1, 60).await;

    assert_eq!(fail_stalled(&pool, 1).await.expect("upkeep"), 2);

    for id in [exhausted, also_exhausted] {
        assert_eq!(
            states(&pool, id).await,
            ("failed".into(), vec!["failed".into(), "failed".into()])
        );
    }
    assert_eq!(
        states(&pool, alive).await,
        (
            "in_progress".into(),
            vec!["failed".into(), "in_progress".into()]
        )
    );
    assert_eq!(
        states(&pool, retried).await,
        ("in_progress".into(), vec!["in_progress".into()])
    );
    let completed: bool =
        sqlx::query_scalar("SELECT completed_at IS NOT NULL FROM underway.task WHERE id = $1")
            .bind(exhausted)
            .fetch_one(&pool)
            .await
            .expect("read the task");
    assert!(completed);
    // The key is free: the unique index takes a new pending task under it.
    let next = task(&pool, "pending", 0).await;
    sqlx::query("UPDATE underway.task SET concurrency_key = 'exhausted' WHERE id = $1")
        .bind(next)
        .execute(&pool)
        .await
        .expect("use the key again");
}

#[tokio::test]
async fn a_stale_heartbeat_does_not_fail_a_task_whose_worker_still_holds_its_lock() {
    let (_db, pool) = database().await;
    let keyed = running_task(&pool, "keyed", 2, 60).await;
    let unkeyed = running_task(&pool, "unkeyed", 2, 60).await;
    sqlx::query("UPDATE underway.task SET concurrency_key = NULL WHERE id = $1")
        .bind(unkeyed)
        .execute(&pool)
        .await
        .expect("drop the key");
    let dead = running_task(&pool, "dead", 2, 60).await;
    // What a worker holds while it runs a task: the key, or else the task ID.
    let mut worker = pool.begin().await.expect("begin");
    for key in ["keyed".to_owned(), unkeyed.to_string()] {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
            .bind(key)
            .execute(&mut *worker)
            .await
            .expect("lock as the worker does");
    }

    // One per transaction, so a live task must not take the place of the dead one.
    assert_eq!(fail_stalled(&pool, 1).await.expect("upkeep"), 1);
    assert_eq!(states(&pool, dead).await.0, "failed");
    for id in [keyed, unkeyed] {
        assert_eq!(
            states(&pool, id).await,
            (
                "in_progress".into(),
                vec!["failed".into(), "in_progress".into()]
            )
        );
    }

    worker.rollback().await.expect("the worker dies");
    assert_eq!(fail_stalled(&pool, 100).await.expect("upkeep"), 2);
    for id in [keyed, unkeyed] {
        assert_eq!(states(&pool, id).await.0, "failed");
    }
}
