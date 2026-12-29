//! One notification listener serves every worker and scheduler of a process (a local change of
//! the vendored Underway copy), on a real PostgreSQL 17 queue.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::db;
use ats_core::testing::{self, TestDatabase};
use ats_workers::{NOOP_JOB, Noop, WorkerSettings, Workers};
use common::proxy::Proxy;
use common::{DONE_CHANNEL, DONE_TRIGGER};
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::{Semaphore, mpsc};
use underway::listener::{SharedListener, Signal};
use underway::queue::graceful_shutdown;
use underway::{Job, To};

const WAIT: Duration = Duration::from_secs(60);
/// Long enough that only a notification can start a task during a test.
const NO_POLLING: &str = "PT1H";
/// Well below the polling period of a supervised worker.
const WOKEN_WAIT: Duration = Duration::from_secs(20);
const FIRST: &str = "test.first";
const SECOND: &str = "test.second";

async fn database() -> (TestDatabase, PgPool) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    (database, pool)
}

/// A job whose task reports its number, then waits for a permit of `gate`.
async fn job(
    name: &'static str,
    pool: &PgPool,
    gate: Arc<Semaphore>,
) -> (Job<u32, ()>, mpsc::UnboundedReceiver<u32>) {
    let (sent, ran) = mpsc::unbounded_channel();
    let job = Job::builder()
        .step(move |_, number: u32| {
            let sent = sent.clone();
            let gate = gate.clone();
            async move {
                sent.send(number).expect("the test listens");
                gate.acquire().await.expect("gate").forget();
                sent.send(number).expect("the test listens");
                To::done()
            }
        })
        .name(name)
        .pool(pool.clone())
        .build()
        .await
        .expect("job");
    (job, ran)
}

fn open_gate() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(1_000))
}

type Running = tokio::task::JoinHandle<Result<(), underway::worker::Error>>;

fn run(job: &Job<u32, ()>, listener: &SharedListener) -> Running {
    let mut worker = job.worker();
    worker.set_shared_listener(listener.clone());
    tokio::spawn(async move { worker.run_every(NO_POLLING.parse().expect("span")).await })
}

async fn next<T>(receiver: &mut mpsc::UnboundedReceiver<T>) -> T {
    tokio::time::timeout(WAIT, receiver.recv())
        .await
        .expect("in time")
        .expect("open")
}

/// Waits for a task to start and to end.
async fn ran(receiver: &mut mpsc::UnboundedReceiver<u32>, number: u32) {
    assert_eq!(next(receiver).await, number);
    assert_eq!(next(receiver).await, number);
}

async fn ended(worker: Running) -> Result<(), underway::worker::Error> {
    tokio::time::timeout(WAIT, worker)
        .await
        .expect("the worker stopped")
        .expect("worker task")
}

/// The backends that listen.
async fn listeners(pool: &PgPool) -> Vec<i32> {
    sqlx::query_scalar(
        "SELECT pid FROM pg_stat_activity
         WHERE datname = current_database() AND state = 'idle'
           AND query LIKE 'LISTEN%underway_shutdown%task_change%'",
    )
    .fetch_all(pool)
    .await
    .expect("pg_stat_activity")
}

#[tokio::test]
async fn a_task_change_signals_the_subscribers_of_its_queue_alone() {
    let (_database, pool) = database().await;
    let listener = SharedListener::start(&pool).await.expect("listener");
    let (first, _ran) = job(FIRST, &pool, open_gate()).await;
    let (second, _ran_second) = job(SECOND, &pool, open_gate()).await;
    let mut to_first = listener.subscribe(FIRST);
    let mut to_second = listener.subscribe(SECOND);

    for (job, number) in [(&first, 1), (&second, 2), (&first, 3)] {
        job.enqueue(&number).await.expect("enqueue");
    }
    // Notifications arrive in commit order, so all three are dispatched once the first queue has
    // heard both of its own.
    let mut heard = 0;
    while heard < 2 {
        match tokio::time::timeout(WAIT, to_first.next())
            .await
            .expect("signal")
        {
            Signal::Tasks(changes) => heard += changes,
            other => panic!("unexpected signal: {other:?}"),
        }
    }
    assert_eq!(heard, 2);
    let signal = tokio::time::timeout(WAIT, to_second.next())
        .await
        .expect("signal");
    assert_eq!(signal, Signal::Tasks(1));
}

#[tokio::test]
async fn workers_of_one_listener_run_new_tasks_without_polling() {
    let (_database, pool) = database().await;
    let listener = SharedListener::start(&pool).await.expect("listener");
    let (first, mut ran_first) = job(FIRST, &pool, open_gate()).await;
    let (second, mut ran_second) = job(SECOND, &pool, open_gate()).await;
    let _first = run(&first, &listener);
    let _second = run(&second, &listener);

    for number in 1..=3 {
        first.enqueue(&number).await.expect("enqueue");
        ran(&mut ran_first, number).await;
        second.enqueue(&number).await.expect("enqueue");
        ran(&mut ran_second, number).await;
    }
    assert_eq!(listeners(&pool).await.len(), 1);
}

#[tokio::test]
async fn a_task_enqueued_while_the_listener_was_down_runs_after_the_reconnect() {
    let (database, pool) = database().await;
    let mut proxy = Proxy::start(database.connect_options());
    // Only the listener goes through the proxy: refusing a connection a task needs would leave
    // that task to its heartbeat timeout.
    let listener = SharedListener::start(&proxy.pool(&database))
        .await
        .expect("listener");
    let (first, mut ran_first) = job(FIRST, &pool, open_gate()).await;
    let _worker = run(&first, &listener);
    first.enqueue(&1).await.expect("enqueue");
    ran(&mut ran_first, 1).await;
    let lost = listeners(&pool).await;

    proxy.refuse();
    sqlx::query("SELECT pg_terminate_backend(pid, 60000) FROM unnest($1::int[]) AS pid")
        .bind(&lost)
        .execute(&pool)
        .await
        .expect("terminate");
    first.enqueue(&2).await.expect("enqueue");
    proxy.restore_after_refusing(1).await;

    ran(&mut ran_first, 2).await;
    let now = listeners(&pool).await;
    assert_eq!(now.len(), 1);
    assert_ne!(now, lost);
}

#[tokio::test]
async fn a_shutdown_notification_ends_every_worker_once_its_task_is_done() {
    let (_database, pool) = database().await;
    let listener = SharedListener::start(&pool).await.expect("listener");
    let gate = Arc::new(Semaphore::new(0));
    let (first, mut ran_first) = job(FIRST, &pool, gate.clone()).await;
    let (second, _ran) = job(SECOND, &pool, open_gate()).await;
    let busy = run(&first, &listener);
    let idle = run(&second, &listener);
    first.enqueue(&1).await.expect("enqueue");
    assert_eq!(next(&mut ran_first).await, 1);

    graceful_shutdown(&pool).await.expect("notify");
    ended(idle).await.expect("idle worker");
    assert!(!busy.is_finished(), "the running task was left behind");
    gate.add_permits(1);
    ended(busy).await.expect("busy worker");
    assert_eq!(next(&mut ran_first).await, 1);
}

#[tokio::test]
async fn a_closed_pool_ends_the_workers_of_the_listener() {
    let (_database, pool) = database().await;
    let listener = SharedListener::start(&pool).await.expect("listener");
    let (first, mut ran_first) = job(FIRST, &pool, open_gate()).await;
    let worker = run(&first, &listener);
    first.enqueue(&1).await.expect("enqueue");
    ran(&mut ran_first, 1).await;

    tokio::time::timeout(WAIT, pool.close())
        .await
        .expect("the listener gives its connection back");
    let err = ended(worker).await.expect_err("the pool is closed");
    assert!(err.to_string().contains("closed"), "{err}");
    let err = ended(run(&first, &listener))
        .await
        .expect_err("the pool is closed");
    assert!(err.to_string().contains("closed"), "{err}");
}

#[tokio::test]
async fn a_worker_the_supervisor_started_again_is_woken_by_new_tasks() {
    let (_database, pool) = database().await;
    sqlx::raw_sql(DONE_TRIGGER)
        .execute(&pool)
        .await
        .expect("install the completion trigger");
    let mut done = PgListener::connect_with(&pool).await.expect("listener");
    done.listen(DONE_CHANNEL).await.expect("listen");
    let workers = Workers::start_with(pool.clone(), WorkerSettings::new(testing::digest_keys()))
        .await
        .expect("start workers");
    let mut ended_runs = workers.ended_runs();
    let jobs = workers.jobs();
    let runs = (jobs.len() + jobs.iter().filter(|(_, scheduled)| *scheduled).count()) as u64;
    workers.noop().enqueue(&Noop {}).await.expect("enqueue");
    common::done_of(&mut done, NOOP_JOB).await;

    graceful_shutdown(&pool).await.expect("notify");
    tokio::time::timeout(WAIT, ended_runs.wait_for(|ended| *ended >= runs))
        .await
        .expect("every worker and scheduler ended")
        .expect("supervisor");

    workers.noop().enqueue(&Noop {}).await.expect("enqueue");
    common::done_of(&mut done, NOOP_JOB).await;
    // The restarted worker may have found that task on its first poll. It is up now and its next
    // poll is a minute away, so only a notification starts this one in time.
    workers.noop().enqueue(&Noop {}).await.expect("enqueue");
    tokio::time::timeout(WOKEN_WAIT, common::done_of(&mut done, NOOP_JOB))
        .await
        .expect("the restarted worker was woken");
    workers.shutdown().await.expect("shutdown");
}
