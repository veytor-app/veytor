//! A scheduler that loses its shutdown listener keeps waiting for the same tick and pauses before
//! it listens again (a local change of the vendored Underway copy), on a real PostgreSQL 17 queue.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::db;
use ats_core::testing::TestDatabase;
use common::proxy::Proxy;
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::time::Instant;
use underway::{Job, Scheduler, To};

const QUEUE: &str = "test.scheduled";
/// Bounds every wait on a signal.
const WAIT: Duration = Duration::from_secs(60);

struct Running {
    /// The next run of the schedule.
    tick: Timestamp,
    /// Reaches the database directly.
    pool: PgPool,
    proxy: Proxy,
    scheduler: Arc<Scheduler<Job<(), ()>>>,
    run: tokio::task::JoinHandle<()>,
    added: PgListener,
    _database: TestDatabase,
}

/// Starts a daily scheduler behind the proxy, with its next tick `seconds` after the database is
/// ready, so that the time the database takes does not count against the tick.
async fn start(seconds: i64) -> Running {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    sqlx::raw_sql(
        "CREATE FUNCTION public.test_task_added() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN PERFORM pg_notify('test_task_added', ''); RETURN NEW; END $$;
         CREATE TRIGGER test_task_added AFTER INSERT ON underway.task
           FOR EACH ROW EXECUTE FUNCTION public.test_task_added();",
    )
    .execute(&pool)
    .await
    .expect("install the enqueue trigger");
    let mut added = PgListener::connect_with(&pool).await.expect("listener");
    added.listen("test_task_added").await.expect("listen");

    let proxy = Proxy::start(database.connect_options());
    let job = Job::<(), ()>::builder()
        .step(|_cx, ()| async move { To::done() })
        .name(QUEUE)
        .pool(proxy.pool(&database))
        .build()
        .await
        .expect("build the job");
    let tick = tick_in(seconds);
    let at = tick.to_zoned(TimeZone::UTC);
    let daily = format!("{} {} {} * * *[UTC]", at.second(), at.minute(), at.hour());
    job.schedule(&daily.parse().expect("schedule"), &())
        .await
        .expect("record the schedule");
    let scheduler = Arc::new(job.scheduler());
    let running = scheduler.clone();
    let run = tokio::spawn(async move { running.run().await.expect("scheduler") });
    Running {
        tick,
        pool,
        proxy,
        scheduler,
        run,
        added,
        _database: database,
    }
}

/// Once the scheduler waits for its tick, refuses new connections and ends every connection it
/// has but the one of its lock, so that its listener fails on every try.
async fn lose_the_listener(running: &Running) {
    tokio::time::timeout(WAIT, async {
        // It listens, and then looks for a missed tick: the last query before it waits.
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT count(*) = 2 FROM (VALUES ('LISTEN%underway_shutdown%'), ('select (extract(epoch from max(created_at))%'))
                   AS expected (query)
                 WHERE EXISTS (SELECT 1 FROM pg_stat_activity a
                   WHERE a.datname = current_database() AND a.state = 'idle'
                     AND a.query LIKE expected.query)",
            )
            .fetch_one(&running.pool)
            .await
            .expect("pg_stat_activity");
            if waiting {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the scheduler waits");
    running.proxy.refuse();
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
         WHERE datname = current_database() AND backend_type = 'client backend'
           AND pid <> pg_backend_pid()
           AND query NOT LIKE 'LISTEN%test_task_added%'
           AND pid NOT IN (SELECT pid FROM pg_locks WHERE locktype = 'advisory')",
    )
    .execute(&running.pool)
    .await
    .expect("terminate");
}

/// When the proxy refused the next connection.
async fn refused(running: &mut Running) -> Instant {
    tokio::time::timeout(WAIT, running.proxy.refused.recv())
        .await
        .expect("the scheduler tries to listen again")
        .expect("proxy thread")
}

/// A tick `seconds` from now, on a whole second.
fn tick_in(seconds: i64) -> Timestamp {
    Timestamp::from_second(Timestamp::now().as_second() + seconds).expect("time")
}

#[tokio::test]
async fn a_tick_is_enqueued_once_on_time_while_the_listener_keeps_failing() {
    // Tries fail after about 0, 1, 3 and 7 seconds, and the next is at about 15: the database
    // comes back and the tick falls inside that pause.
    let mut running = start(11).await;
    lose_the_listener(&running).await;
    for _ in 0..4 {
        refused(&mut running).await;
    }
    running.proxy.accept();

    tokio::time::timeout(WAIT, running.added.recv())
        .await
        .expect("the tick is enqueued")
        .expect("notification");
    let stamped: Vec<i64> = sqlx::query_scalar(
        "SELECT (extract(epoch from created_at) * 1000000)::bigint
         FROM underway.task WHERE task_queue_name = $1",
    )
    .bind(QUEUE)
    .fetch_all(&running.pool)
    .await
    .expect("tasks");
    assert_eq!(stamped.len(), 1);
    let late = Timestamp::from_microsecond(stamped[0])
        .expect("time")
        .duration_since(running.tick);
    assert!(
        late < SignedDuration::from_secs(2),
        "the pause delayed the tick by {late:?}"
    );

    running.scheduler.shutdown();
    tokio::time::timeout(WAIT, running.run)
        .await
        .expect("the scheduler stops")
        .expect("scheduler task");
}

#[tokio::test]
async fn repeated_listener_errors_pause_and_a_shutdown_ends_the_pause_at_once() {
    let mut running = start(12 * 60 * 60).await;
    lose_the_listener(&running).await;

    let first = refused(&mut running).await;
    let second = refused(&mut running).await;
    let third = refused(&mut running).await;
    assert!(second - first >= Duration::from_millis(900), "no pause");
    assert!(
        third - second >= Duration::from_millis(1900),
        "the pause did not double"
    );

    // The pause now is four seconds.
    running.scheduler.shutdown();
    tokio::time::timeout(Duration::from_secs(2), running.run)
        .await
        .expect("the shutdown does not wait out the pause")
        .expect("scheduler task");
    let locks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_locks
         WHERE locktype = 'advisory'
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .fetch_one(&running.pool)
    .await
    .expect("locks");
    assert_eq!(locks, 0);
}
