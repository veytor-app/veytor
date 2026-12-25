//! A scheduler run enqueues once for the ticks nobody was there for, on a real PostgreSQL 17 queue.

mod common;

use std::time::Duration;

use ats_core::db;
use ats_core::privacy::jobs::RETENTION_SWEEP_JOB;
use ats_core::testing::{self, TestDatabase};
use ats_workers::{WorkerSettings, Workers};
use common::{DONE_CHANNEL, DONE_TRIGGER};
use jiff::{Timestamp, ToSpan, tz::TimeZone};
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use underway::{Job, To};

const QUEUE: &str = "test.daily";

/// A migrated database.
async fn database() -> (TestDatabase, PgPool) {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    (db, pool)
}

/// A daily schedule whose ticks are half a day away, so none fires while a test runs.
fn daily() -> String {
    let hour = Timestamp::now()
        .checked_add(12.hours())
        .expect("time")
        .to_zoned(TimeZone::UTC)
        .hour();
    format!("0 0 {hour} * * *[UTC]")
}

async fn tasks(pool: &PgPool, queue: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM underway.task WHERE task_queue_name = $1")
        .bind(queue)
        .fetch_one(pool)
        .await
        .expect("count tasks")
}

/// Moves every task of `queue` `days` into the past, as if nothing had been enqueued since.
async fn age_tasks(pool: &PgPool, queue: &str, days: i32) {
    sqlx::query(
        "UPDATE underway.task SET created_at = created_at - make_interval(days => $2)
         WHERE task_queue_name = $1",
    )
    .bind(queue)
    .bind(days)
    .execute(pool)
    .await
    .expect("age the tasks");
}

#[tokio::test]
async fn a_run_enqueues_once_for_all_the_ticks_missed_since_the_last_one() {
    let (_db, pool) = database().await;
    let job = Job::<(), ()>::builder()
        .step(|_cx, ()| async move { To::done() })
        .name(QUEUE)
        .pool(pool.clone())
        .build()
        .await
        .expect("build the job");
    job.schedule(&daily().parse().expect("schedule"), &())
        .await
        .expect("record the schedule");
    // A scheduler told to stop before it runs does what a run does on its start, then ends.
    let run = || async {
        let scheduler = job.scheduler();
        scheduler.shutdown();
        scheduler.run().await.expect("scheduler run");
    };

    run().await;
    assert_eq!(tasks(&pool, QUEUE).await, 0, "the queue never ran");

    job.enqueue(&()).await.expect("enqueue");
    run().await;
    assert_eq!(tasks(&pool, QUEUE).await, 1, "no tick was missed");

    age_tasks(&pool, QUEUE, 3).await;
    run().await;
    assert_eq!(tasks(&pool, QUEUE).await, 2, "three ticks give one task");
    run().await;
    assert_eq!(tasks(&pool, QUEUE).await, 2, "the ticks are covered now");
}

#[tokio::test]
async fn two_sets_of_workers_catch_up_a_missed_run_once() {
    let (_db, pool) = database().await;
    let mut done = PgListener::connect_with(&pool).await.expect("listener");
    done.listen(DONE_CHANNEL).await.expect("listen");
    sqlx::raw_sql(DONE_TRIGGER)
        .execute(&pool)
        .await
        .expect("install the completion trigger");
    let schedule = daily();
    let settings = || {
        let mut settings = WorkerSettings::new(testing::digest_keys());
        settings.retention_sweep = schedule.parse().expect("schedule");
        settings.restart.standby = Duration::from_millis(100);
        settings
    };
    // A sweep that ran three days ago, then a server that was down.
    let before = Workers::start_with(pool.clone(), settings())
        .await
        .expect("start workers");
    before
        .retention_sweep()
        .enqueue(&Default::default())
        .await
        .expect("enqueue");
    common::done_of(&mut done, RETENTION_SWEEP_JOB).await;
    before.shutdown().await.expect("shutdown");
    age_tasks(&pool, RETENTION_SWEEP_JOB, 3).await;

    let (first, second) = tokio::join!(
        Workers::start_with(pool.clone(), settings()),
        Workers::start_with(pool.clone(), settings()),
    );
    let (first, second) = (first.expect("first"), second.expect("second"));
    common::done_of(&mut done, RETENTION_SWEEP_JOB).await;
    // The other set takes the lock over once the holder stops, and finds nothing to do.
    first.shutdown().await.expect("shutdown");
    second.shutdown().await.expect("shutdown");

    assert_eq!(tasks(&pool, RETENTION_SWEEP_JOB).await, 2);
}
