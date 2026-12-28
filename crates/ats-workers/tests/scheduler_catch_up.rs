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

/// Records `queue`'s last enqueue as stamped at `at`.
async fn stamp_tasks(pool: &PgPool, queue: &str, at: Timestamp) {
    sqlx::query(
        "UPDATE underway.task SET created_at = to_timestamp($2::float8 / 1000000)
         WHERE task_queue_name = $1",
    )
    .bind(queue)
    .bind(at.as_microsecond())
    .execute(pool)
    .await
    .expect("stamp the tasks");
}

/// What a run of `queue`'s scheduler does on its start, after its last enqueue was stamped at
/// `last`: the number of tasks it adds.
async fn caught_up(pool: &PgPool, queue: &'static str, schedule: &str, last: Timestamp) -> i64 {
    let job = Job::<(), ()>::builder()
        .step(|_cx, ()| async move { To::done() })
        .name(queue)
        .pool(pool.clone())
        .build()
        .await
        .expect("build the job");
    job.schedule(&schedule.parse().expect("schedule"), &())
        .await
        .expect("record the schedule");
    sqlx::query("DELETE FROM underway.task WHERE task_queue_name = $1")
        .bind(queue)
        .execute(pool)
        .await
        .expect("clear the queue");
    job.enqueue(&()).await.expect("enqueue");
    stamp_tasks(pool, queue, last).await;
    let scheduler = job.scheduler();
    scheduler.shutdown();
    scheduler.run().await.expect("scheduler run");
    tasks(pool, queue).await - 1
}

/// The last multiple of `seconds` that is not after `at`.
fn floor(at: Timestamp, seconds: i64) -> Timestamp {
    Timestamp::from_second(at.as_second() - at.as_second().rem_euclid(seconds)).expect("time")
}

/// A holder whose clock was fast enqueued a tick early, so the database stamped it before the
/// tick. The next holder must not enqueue that tick a second time.
#[tokio::test]
async fn an_enqueue_stamped_shortly_before_its_tick_is_not_repeated() {
    let (_db, pool) = database().await;
    // A daily tick one hour ago.
    let tick = floor(Timestamp::now().checked_sub(1.hour()).expect("time"), 60);
    let at = tick.to_zoned(TimeZone::UTC);
    let daily = format!("0 {} {} * * *[UTC]", at.minute(), at.hour());

    for (early, added) in [(1, 0), (2, 0), (3, 1)] {
        let last = tick.checked_sub(early.seconds()).expect("time");
        assert_eq!(
            caught_up(&pool, QUEUE, &daily, last).await,
            added,
            "stamped {early} s before the tick"
        );
    }
}

#[tokio::test]
async fn a_missed_tick_of_a_ten_second_schedule_is_still_enqueued() {
    let (_db, pool) = database().await;
    // The enqueue of the tick before the latest one: the latest one was missed.
    let last = floor(Timestamp::now(), 10)
        .checked_sub(10.seconds())
        .expect("time");
    assert_eq!(
        caught_up(&pool, QUEUE, "*/10 * * * * *[UTC]", last).await,
        1
    );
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
