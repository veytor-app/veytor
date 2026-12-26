//! An Underway worker listens for task changes and for the shutdown on one connection (a local
//! change of the vendored copy), and both still arrive after that connection is lost.

use std::time::Duration;

use ats_core::db;
use ats_core::testing::TestDatabase;
use sqlx::PgPool;
use tokio::sync::mpsc;
use underway::queue::graceful_shutdown;
use underway::{Job, To};

const WAIT: Duration = Duration::from_secs(30);
/// Long enough that only a notification can start a task during a test.
const NO_POLLING: &str = "PT1H";

struct Running {
    pool: PgPool,
    job: Job<u32, ()>,
    ran: mpsc::UnboundedReceiver<u32>,
    worker: tokio::task::JoinHandle<Result<(), underway::worker::Error>>,
    _database: TestDatabase,
}

async fn start() -> Running {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (sent, ran) = mpsc::unbounded_channel();
    let job = Job::builder()
        .step(move |_, number: u32| {
            let sent = sent.clone();
            async move {
                sent.send(number).expect("the test listens");
                To::done()
            }
        })
        .name("test.shared_listener")
        .pool(pool.clone())
        .build()
        .await
        .expect("job");
    let worker = job.worker();
    let worker =
        tokio::spawn(async move { worker.run_every(NO_POLLING.parse().expect("span")).await });
    Running {
        pool,
        job,
        ran,
        worker,
        _database: database,
    }
}

/// The backend of the worker's listener, once one other than `lost` listens.
async fn listener(pool: &PgPool, lost: Option<i32>) -> i32 {
    tokio::time::timeout(WAIT, async {
        loop {
            let pids: Vec<i32> = sqlx::query_scalar(
                "SELECT pid FROM pg_stat_activity
                 WHERE datname = current_database() AND state = 'idle'
                   AND query LIKE 'LISTEN%underway_shutdown%task_change%'",
            )
            .fetch_all(pool)
            .await
            .expect("pg_stat_activity");
            if let [pid] = pids[..]
                && Some(pid) != lost
            {
                break pid;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("one listener on both channels")
}

async fn runs_a_new_task(running: &mut Running, number: u32) {
    running.job.enqueue(&number).await.expect("enqueue");
    let ran = tokio::time::timeout(WAIT, running.ran.recv())
        .await
        .expect("the notification started the task");
    assert_eq!(ran, Some(number));
}

async fn stops_on_the_shutdown_notification(running: Running) {
    graceful_shutdown(&running.pool).await.expect("notify");
    tokio::time::timeout(WAIT, running.worker)
        .await
        .expect("the worker stopped")
        .expect("worker task")
        .expect("worker");
}

#[tokio::test]
async fn a_worker_runs_a_new_task_on_the_task_change_notification() {
    let mut running = start().await;
    listener(&running.pool, None).await;
    runs_a_new_task(&mut running, 1).await;
}

#[tokio::test]
async fn a_worker_stops_on_the_shutdown_notification() {
    let running = start().await;
    listener(&running.pool, None).await;
    stops_on_the_shutdown_notification(running).await;
}

#[tokio::test]
async fn a_worker_hears_both_channels_again_after_its_listener_is_lost() {
    let mut running = start().await;
    let first = listener(&running.pool, None).await;
    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(first)
        .execute(&running.pool)
        .await
        .expect("terminate");
    listener(&running.pool, Some(first)).await;
    runs_a_new_task(&mut running, 2).await;
    stops_on_the_shutdown_notification(running).await;
}
