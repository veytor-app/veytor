//! A running Underway worker joins its finished processing tasks (a local change of the vendored
//! copy): a panic is logged at once, without its text, and nothing finished stays in memory.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::db;
use ats_core::testing::TestDatabase;
use common::logs;
use tokio::sync::mpsc;
use underway::{Job, To, Worker};

const QUEUE: &str = "test.processing";
const MARKER: &str = "marker-7f3a-must-not-be-logged";
/// Bounds every wait on a signal.
const WAIT: Duration = Duration::from_secs(60);
/// The step panics on this input.
const PANIC: u32 = 0;

struct Running {
    job: Job<u32, ()>,
    ran: mpsc::UnboundedReceiver<u32>,
    lines: mpsc::UnboundedReceiver<String>,
    seen: Vec<String>,
    worker: Arc<Worker<Job<u32, ()>>>,
    run: tokio::task::JoinHandle<Result<(), underway::worker::Error>>,
    _logs: tracing::subscriber::DefaultGuard,
    _database: TestDatabase,
}

/// Starts a worker whose logs the test reads. The test's runtime has one thread, so the thread's
/// subscriber sees the spawned tasks too.
async fn start() -> Running {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (logs, lines) = logs::capture();
    let (sent, ran) = mpsc::unbounded_channel();
    let job = Job::builder()
        .step(move |_, number: u32| {
            let sent = sent.clone();
            async move {
                assert_ne!(number, PANIC, "{MARKER}");
                sent.send(number).expect("the test listens");
                To::done()
            }
        })
        .name(QUEUE)
        .pool(pool)
        .build()
        .await
        .expect("job");
    let worker = Arc::new(job.worker());
    let running = worker.clone();
    let run = tokio::spawn(async move {
        let period = "PT1H".parse().expect("span");
        running.run_every(period).await
    });
    Running {
        job,
        ran,
        lines,
        seen: Vec::new(),
        worker,
        run,
        _logs: logs,
        _database: database,
    }
}

async fn runs_a_task(running: &mut Running, number: u32) {
    running.job.enqueue(&number).await.expect("enqueue");
    let ran = tokio::time::timeout(WAIT, running.ran.recv())
        .await
        .expect("the task runs");
    assert_eq!(ran, Some(number));
}

async fn stop(running: &mut Running) {
    running.worker.shutdown();
    tokio::time::timeout(WAIT, &mut running.run)
        .await
        .expect("the worker stops")
        .expect("worker task")
        .expect("worker");
    while let Ok(line) = running.lines.try_recv() {
        running.seen.push(line);
    }
}

#[tokio::test]
async fn a_panic_is_logged_while_the_worker_runs_without_its_text() {
    let mut running = start().await;
    running.job.enqueue(&PANIC).await.expect("enqueue");
    let error = tokio::time::timeout(WAIT, async {
        loop {
            let line = running.lines.recv().await.expect("logs");
            running.seen.push(line.clone());
            if line.starts_with("ERROR") {
                break line;
            }
        }
    })
    .await
    .expect("the panic is logged while the worker runs");
    assert!(error.contains(QUEUE), "{error}");
    assert!(error.contains("panicked=true"), "{error}");

    runs_a_task(&mut running, 1).await;
    stop(&mut running).await;

    let errors: Vec<_> = running
        .seen
        .iter()
        .filter(|line| line.starts_with("ERROR"))
        .collect();
    assert_eq!(errors.len(), 1, "{errors:?}");
    let leaked: Vec<_> = running
        .seen
        .iter()
        .filter(|line| line.contains(MARKER))
        .collect();
    assert!(leaked.is_empty(), "{leaked:?}");
}

/// The number of processing tasks the worker held when it last started one, from the field of its
/// own span.
fn held(running: &mut Running) -> Option<usize> {
    let mut held = None;
    while let Ok(line) = running.lines.try_recv() {
        if line.starts_with("SPAN trigger_task_processing")
            && let Some((_, rest)) = line.split_once(" processing=")
        {
            held = rest.split(' ').next().and_then(|count| count.parse().ok());
        }
    }
    held
}

#[tokio::test]
async fn finished_processing_tasks_leave_the_running_worker() {
    const MANY: u32 = 30;
    // What may still be unfinished when the next task arrives.
    const UNFINISHED: usize = 5;

    let mut running = start().await;
    for number in 1..=MANY {
        runs_a_task(&mut running, number).await;
    }
    // A task that has just run may not have ended yet, so look again after each further task.
    // Without the joins the count only grows, and never comes back under the bound.
    let mut last = None;
    for number in MANY + 1..=2 * MANY {
        runs_a_task(&mut running, number).await;
        last = held(&mut running).or(last);
        if last.is_some_and(|held| held <= UNFINISHED) {
            break;
        }
    }
    let last = last.expect("the worker started a processing task");
    assert!(last <= UNFINISHED, "the worker holds {last} tasks");
    stop(&mut running).await;
}
