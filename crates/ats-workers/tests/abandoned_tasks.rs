//! A task whose processing ends early (a panic, a lost database connection, a dropped future) is
//! dequeued again by the same process, and no heartbeat outlives the abandoned attempt. A worker
//! whose database keeps failing pauses between tries, and ends when its pool is closed.
//!
//! Nothing here waits for a fixed time: every wait ends on a notification the queue's own
//! committed rows send. Time passing is measured in the beats of a healthy witness task.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use ats_core::db;
use ats_core::testing::TestDatabase;
use jiff::{Span, ToSpan};
use sqlx::{PgPool, Postgres, Transaction, postgres::PgListener};
use tokio::sync::{Notify, Semaphore};
use underway::{Queue, Task, Worker, task::TaskId};

const QUEUE: &str = "test.abandoned";
const CHANNEL: &str = "talvoro_test_abandoned";
/// A bound on each wait, not a delay.
const WAIT: Duration = Duration::from_secs(60);
/// A bound on how long a worker that has to stop may take, shorter than the pause it is in.
const PROMPT: Duration = Duration::from_secs(5);
/// Beats of the witness after which a live heartbeat of the same interval has beaten too.
const WITNESS_BEATS: usize = 3;

/// Notifies `<task id>:<state>` when a task's state changes and `<task id>:beat` on a heartbeat.
const TRIGGERS: &str = r#"
CREATE FUNCTION public.test_abandoned() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.state IS DISTINCT FROM OLD.state THEN
    PERFORM pg_notify('talvoro_test_abandoned', NEW.id::text || ':' || NEW.state::text);
  ELSIF NEW.last_heartbeat_at IS DISTINCT FROM OLD.last_heartbeat_at THEN
    PERFORM pg_notify('talvoro_test_abandoned', NEW.id::text || ':beat');
  END IF;
  RETURN NEW;
END $$;
CREATE TRIGGER test_abandoned AFTER UPDATE ON underway.task
  FOR EACH ROW EXECUTE FUNCTION public.test_abandoned();
"#;

/// What the first attempt of a task does. Every later attempt succeeds at once.
#[derive(Clone, Copy)]
enum FirstAttempt {
    Panic,
    /// Ends the server process that holds the task's transaction, then returns `Ok`.
    LoseConnection,
    /// Stays in the handler until the test ends it.
    Hold,
}

#[derive(Clone)]
struct Probe {
    pool: PgPool,
    first: FirstAttempt,
    attempts: Arc<AtomicUsize>,
    started: Arc<Notify>,
    release: Arc<Semaphore>,
}

impl Probe {
    fn new(pool: &PgPool, first: FirstAttempt) -> Self {
        Self {
            pool: pool.clone(),
            first,
            attempts: Arc::default(),
            started: Arc::default(),
            release: Arc::new(Semaphore::new(0)),
        }
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }
}

impl Task for Probe {
    type Input = ();
    type Output = ();

    async fn execute(
        &self,
        mut tx: Transaction<'_, Postgres>,
        (): Self::Input,
    ) -> underway::task::Result<()> {
        if self.attempts.fetch_add(1, Ordering::SeqCst) > 0 {
            return Ok(());
        }
        self.started.notify_one();
        match self.first {
            FirstAttempt::Panic => panic!("the first attempt panics"),
            FirstAttempt::LoseConnection => {
                let backend: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
                // With a timeout, the call returns once the process is gone.
                let ended: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, 30000)")
                    .bind(backend)
                    .fetch_one(&self.pool)
                    .await
                    .unwrap();
                assert!(ended, "the task's connection was not ended");
            }
            FirstAttempt::Hold => self.release.acquire().await.unwrap().forget(),
        }
        Ok(())
    }

    fn heartbeat(&self) -> Span {
        1.second()
    }
}

/// The notifications of the triggers, counted while waiting for one of them.
struct Events {
    listener: PgListener,
    seen: HashMap<String, usize>,
}

impl Events {
    /// Waits until `event` of `task` has arrived `count` times since the last `forget`.
    async fn wait(&mut self, task: TaskId, event: &str, count: usize) {
        let wanted = format!("{}:{event}", task.as_hyphenated());
        tokio::time::timeout(WAIT, async {
            while self.seen.get(&wanted).copied().unwrap_or(0) < count {
                let notification = self.listener.recv().await.expect("notification");
                *self
                    .seen
                    .entry(notification.payload().to_owned())
                    .or_default() += 1;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no {count} x {event} of the task within the wait bound"));
    }

    fn forget(&mut self) {
        self.seen.clear();
    }
}

struct Setup {
    _database: TestDatabase,
    pool: PgPool,
    events: Events,
}

async fn setup() -> Setup {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    sqlx::raw_sql(TRIGGERS)
        .execute(&pool)
        .await
        .expect("install the triggers");
    let mut listener = PgListener::connect_with(&pool).await.expect("listener");
    listener.listen(CHANNEL).await.expect("listen");
    Setup {
        _database: database,
        pool,
        events: Events {
            listener,
            seen: HashMap::new(),
        },
    }
}

async fn queue(pool: &PgPool, name: &str) -> Arc<Queue<Probe>> {
    Arc::new(
        Queue::builder()
            .name(name)
            .pool(pool.clone())
            .build()
            .await
            .expect("queue"),
    )
}

async fn last_heartbeat(pool: &PgPool, task: TaskId) -> String {
    sqlx::query_scalar("SELECT last_heartbeat_at::text FROM underway.task WHERE id = $1")
        .bind(*task)
        .fetch_one(pool)
        .await
        .expect("read the heartbeat")
}

/// Asserts that the heartbeat of `task` stands still while a healthy task of the same interval,
/// processed beside it, beats again and again.
async fn assert_heartbeat_stopped(setup: &mut Setup, task: TaskId) {
    let witness = Probe::new(&setup.pool, FirstAttempt::Hold);
    let queue = queue(&setup.pool, "test.witness").await;
    let witness_id = queue
        .enqueue(&setup.pool, &witness, &())
        .await
        .expect("enqueue the witness");
    let worker = Worker::new(queue, witness.clone());
    let running = tokio::spawn(async move { worker.process_next_task().await });

    setup.events.forget();
    // A beat that was in flight when the attempt ended has landed by the witness's first ones.
    setup.events.wait(witness_id, "beat", WITNESS_BEATS).await;
    let before = last_heartbeat(&setup.pool, task).await;
    setup.events.forget();
    setup.events.wait(witness_id, "beat", WITNESS_BEATS).await;
    assert_eq!(
        last_heartbeat(&setup.pool, task).await,
        before,
        "the abandoned attempt still sends heartbeats"
    );

    witness.release.add_permits(1);
    running.await.expect("join").expect("the witness succeeds");
    assert_eq!(witness.attempts(), 1, "a task with a heartbeat ran twice");
}

/// Runs a worker whose first attempt ends early, and waits for the same worker to succeed.
async fn assert_same_process_retries(first: FirstAttempt) {
    let mut setup = setup().await;
    let task = Probe::new(&setup.pool, first);
    let queue = queue(&setup.pool, QUEUE).await;
    let task_id = queue
        .enqueue(&setup.pool, &task, &())
        .await
        .expect("enqueue");
    let worker = Worker::new(queue, task.clone());
    let running = tokio::spawn(async move { worker.run_every(100.milliseconds()).await });

    setup.events.wait(task_id, "succeeded", 1).await;
    assert_eq!(task.attempts(), 2);

    running.abort();
    let _ = running.await;
    setup.pool.close().await;
}

#[tokio::test]
async fn a_task_whose_handler_panicked_runs_again_in_the_same_process() {
    assert_same_process_retries(FirstAttempt::Panic).await;
}

#[tokio::test]
async fn a_task_whose_connection_dropped_runs_again_in_the_same_process() {
    assert_same_process_retries(FirstAttempt::LoseConnection).await;
}

/// Processes one attempt that ends early, with no worker loop to take the task again.
async fn assert_exit_stops_the_heartbeat(first: FirstAttempt) {
    let mut setup = setup().await;
    let task = Probe::new(&setup.pool, first);
    let queue = queue(&setup.pool, QUEUE).await;
    let task_id = queue
        .enqueue(&setup.pool, &task, &())
        .await
        .expect("enqueue");
    let worker = Worker::new(queue, task.clone());
    let processing = tokio::spawn(async move { worker.process_next_task().await });

    if matches!(first, FirstAttempt::Hold) {
        tokio::time::timeout(WAIT, task.started.notified())
            .await
            .expect("the handler starts");
        setup.events.wait(task_id, "beat", 1).await;
        processing.abort();
    }
    let outcome = processing.await;
    match first {
        FirstAttempt::Panic => assert!(outcome.expect_err("a panic").is_panic()),
        FirstAttempt::LoseConnection => {
            outcome
                .expect("join")
                .expect_err("recording the result fails");
        }
        FirstAttempt::Hold => assert!(outcome.expect_err("a drop").is_cancelled()),
    }

    assert_heartbeat_stopped(&mut setup, task_id).await;
    setup.pool.close().await;
}

#[tokio::test]
async fn a_panic_stops_the_heartbeat() {
    assert_exit_stops_the_heartbeat(FirstAttempt::Panic).await;
}

#[tokio::test]
async fn a_failed_result_write_stops_the_heartbeat() {
    assert_exit_stops_the_heartbeat(FirstAttempt::LoseConnection).await;
}

#[tokio::test]
async fn a_dropped_processing_future_stops_the_heartbeat() {
    assert_exit_stops_the_heartbeat(FirstAttempt::Hold).await;
}

#[tokio::test]
async fn a_worker_ends_with_an_error_when_its_pool_closes() {
    let Setup {
        _database,
        pool,
        mut events,
    } = setup().await;
    // Its first attempt is over, so the handler succeeds at once.
    let task = Probe::new(&pool, FirstAttempt::Hold);
    task.attempts.store(1, Ordering::SeqCst);
    let queue = queue(&pool, QUEUE).await;
    let task_id = queue.enqueue(&pool, &task, &()).await.expect("enqueue");
    let worker = Worker::new(queue, task);
    // A thread of its own, which nothing joins: a worker that spins without yielding would
    // otherwise starve this test's timeout, or keep its runtime from shutting down.
    let (ended, running) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the worker's runtime");
        let _ = ended.send(runtime.block_on(worker.run_every(100.milliseconds())));
    });
    events.wait(task_id, "succeeded", 1).await;
    // The pool closes only once every connection is back, the listener's included.
    drop(events);

    let closing = tokio::spawn({
        let pool = pool.clone();
        async move { pool.close().await }
    });
    let outcome = tokio::time::timeout(PROMPT, running)
        .await
        .expect("the worker ends")
        .expect("the worker reports how it ended");
    assert!(
        matches!(
            outcome,
            Err(underway::worker::Error::Database(sqlx::Error::PoolClosed))
        ),
        "{outcome:?}"
    );
    closing.await.expect("the pool closes");
}

/// Makes every dequeue of `QUEUE` fail and counts the tries. A sequence keeps its value when the
/// transaction rolls back.
const FAILING_DEQUEUE: &str = r#"
CREATE SEQUENCE public.test_tries;
CREATE FUNCTION public.test_refuse() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  PERFORM nextval('public.test_tries');
  RAISE EXCEPTION 'refused by the test';
END $$;
CREATE TRIGGER test_refuse BEFORE UPDATE ON underway.task
  FOR EACH ROW WHEN (OLD.task_queue_name = 'test.abandoned')
  EXECUTE FUNCTION public.test_refuse();
"#;

#[tokio::test]
async fn a_persistent_error_is_retried_with_a_pause_that_a_shutdown_ends() {
    let mut setup = setup().await;
    sqlx::raw_sql(FAILING_DEQUEUE)
        .execute(&setup.pool)
        .await
        .expect("install the failing dequeue");
    let task = Probe::new(&setup.pool, FirstAttempt::Hold);
    let failing = queue(&setup.pool, QUEUE).await;
    failing
        .enqueue(&setup.pool, &task, &())
        .await
        .expect("enqueue");
    let mut worker = Worker::new(failing, task);
    worker.set_concurrency_limit(1);
    let running = tokio::spawn(async move { worker.run_every(100.milliseconds()).await });

    // Eight beats of a witness are about seven seconds: tries at 0, 1, 3 and 7 seconds, and then
    // a pause of eight.
    let witness = Probe::new(&setup.pool, FirstAttempt::Hold);
    let witness_queue = queue(&setup.pool, "test.witness").await;
    let witness_id = witness_queue
        .enqueue(&setup.pool, &witness, &())
        .await
        .expect("enqueue the witness");
    let witness_worker = Worker::new(witness_queue, witness.clone());
    let beating = tokio::spawn(async move { witness_worker.process_next_task().await });
    setup.events.wait(witness_id, "beat", 8).await;
    let tries: i64 = sqlx::query_scalar("SELECT last_value FROM public.test_tries")
        .fetch_one(&setup.pool)
        .await
        .expect("count the tries");
    assert!((2..=5).contains(&tries), "{tries} tries in eight beats");

    underway::queue::graceful_shutdown(&setup.pool)
        .await
        .expect("tell the worker to stop");
    tokio::time::timeout(PROMPT, running)
        .await
        .expect("the shutdown ends the pause")
        .expect("join")
        .expect("the worker stops cleanly");

    witness.release.add_permits(1);
    beating.await.expect("join").expect("the witness succeeds");
}
