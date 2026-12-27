//! A failed attempt waits its backoff before the next one, however old the task is. The queue
//! counts a task's delay from its creation, so a retry stores the task's age plus the backoff.
//!
//! Nothing here waits for a fixed time: each attempt is processed by hand, and the database
//! clock gives the bounds of the next one.

use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};

use ats_core::db;
use ats_core::testing::TestDatabase;
use jiff::{Span, ToSpan};
use sqlx::{PgPool, Postgres, Transaction};
use underway::{
    Queue, Task, Worker,
    task::{Error, RetryPolicy, TaskId},
};

const BACKOFF_MS: i32 = 600_000;
const BACKOFF_US: i64 = BACKOFF_MS as i64 * 1_000;

/// The database clock, in microseconds since the epoch.
const NOW: &str = "SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint";

#[derive(Clone, Copy)]
enum Ending {
    Fails,
    /// Runs past its timeout.
    Hangs,
}

#[derive(Clone)]
struct Failing {
    pool: PgPool,
    ending: Ending,
    /// The database clock as the last attempt read it, just before it ended.
    ended_at: Arc<AtomicI64>,
}

impl Task for Failing {
    type Input = ();
    type Output = ();

    async fn execute(
        &self,
        _tx: Transaction<'_, Postgres>,
        (): Self::Input,
    ) -> underway::task::Result<()> {
        self.ended_at.store(now(&self.pool).await, Ordering::SeqCst);
        match self.ending {
            Ending::Fails => Err(Error::Retryable("the attempt fails".into())),
            Ending::Hangs => std::future::pending().await,
        }
    }

    fn retry_policy(&self) -> RetryPolicy {
        RetryPolicy::builder()
            .max_attempts(5)
            .initial_interval_ms(BACKOFF_MS)
            .max_interval_ms(BACKOFF_MS)
            .build()
    }

    fn timeout(&self) -> Span {
        match self.ending {
            Ending::Fails => 15.minutes(),
            Ending::Hangs => 5.seconds(),
        }
    }
}

struct Setup {
    _database: TestDatabase,
    pool: PgPool,
    queue: Arc<Queue<Failing>>,
    task: Failing,
    worker: Worker<Failing>,
}

async fn setup(ending: Ending) -> Setup {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let queue = Arc::new(
        Queue::builder()
            .name("test.backoff")
            .pool(pool.clone())
            .build()
            .await
            .expect("queue"),
    );
    let task = Failing {
        pool: pool.clone(),
        ending,
        ended_at: Arc::default(),
    };
    let worker = Worker::new(queue.clone(), task.clone());
    Setup {
        _database: database,
        pool,
        queue,
        task,
        worker,
    }
}

async fn now(pool: &PgPool) -> i64 {
    sqlx::query_scalar(NOW)
        .fetch_one(pool)
        .await
        .expect("read the database clock")
}

impl Setup {
    async fn enqueue(&self) -> TaskId {
        self.queue
            .enqueue(&self.pool, &self.task, &())
            .await
            .expect("enqueue")
    }

    /// Moves the creation of `task` into the past.
    async fn age(&self, task: TaskId, hours: i32) {
        sqlx::query(
            "UPDATE underway.task SET created_at = created_at - make_interval(hours => $2)
             WHERE id = $1",
        )
        .bind(*task)
        .bind(hours)
        .execute(&self.pool)
        .await
        .expect("age the task");
    }

    /// Processes the due task, and checks that its next attempt is one backoff after the end
    /// of this one and that no worker takes it before.
    async fn attempt_and_check_the_wait(&self, task: TaskId) {
        let taken = self.worker.process_next_task().await.expect("process");
        assert_eq!(taken, Some(task));
        let after = now(&self.pool).await;
        let ended_at = self.task.ended_at.load(Ordering::SeqCst);

        let (state, due, days): (String, i64, i32) = sqlx::query_as(
            "SELECT state::text, (extract(epoch FROM created_at + delay) * 1000000)::bigint,
                    extract(day FROM delay)::int4
             FROM underway.task WHERE id = $1",
        )
        .bind(*task)
        .fetch_one(&self.pool)
        .await
        .expect("read the task");
        assert_eq!(state, "pending");
        assert!(
            due >= ended_at + BACKOFF_US,
            "due {due} us is under one backoff after the attempt ended at {ended_at} us"
        );
        assert!(
            due <= after + BACKOFF_US,
            "due {due} us is over one backoff after {after} us"
        );
        // Days would move with the clock changes of the session's time zone.
        assert_eq!(days, 0, "the delay is not stored in seconds");

        let early = self.worker.process_next_task().await.expect("process");
        assert_eq!(early, None, "the task was taken before its backoff");
    }
}

#[tokio::test]
async fn an_old_task_waits_its_backoff_after_a_failure() {
    let setup = setup(Ending::Fails).await;
    let task = setup.enqueue().await;
    setup.age(task, 48).await;

    setup.attempt_and_check_the_wait(task).await;
    setup.pool.close().await;
}

#[tokio::test]
async fn a_new_task_runs_at_once_and_waits_its_backoff_from_the_end_of_the_attempt() {
    let setup = setup(Ending::Fails).await;
    let task = setup.enqueue().await;

    setup.attempt_and_check_the_wait(task).await;
    setup.pool.close().await;
}

#[tokio::test]
async fn an_old_task_waits_its_backoff_after_a_timeout() {
    let setup = setup(Ending::Hangs).await;
    let task = setup.enqueue().await;
    setup.age(task, 48).await;

    setup.attempt_and_check_the_wait(task).await;
    setup.pool.close().await;
}

#[tokio::test]
async fn an_explicit_enqueue_delay_is_kept() {
    let setup = setup(Ending::Fails).await;
    let task = setup
        .queue
        .enqueue_after(&setup.pool, &setup.task, &(), 10.minutes())
        .await
        .expect("enqueue");

    let exact: bool =
        sqlx::query_scalar("SELECT delay = interval '10 minutes' FROM underway.task WHERE id = $1")
            .bind(*task)
            .fetch_one(&setup.pool)
            .await
            .expect("read the delay");
    assert!(exact);
    let early = setup.worker.process_next_task().await.expect("process");
    assert_eq!(early, None);
    setup.pool.close().await;
}
