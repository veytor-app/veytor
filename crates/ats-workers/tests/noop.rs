//! The `system.noop` job runs end to end on a real PostgreSQL 17 queue.

mod common;

use ats_core::db;
use ats_core::testing::TestDatabase;
use ats_workers::{NOOP_JOB, Noop, Workers};
use sqlx::postgres::PgListener;

const DONE_CHANNEL: &str = "talvoro_test_task_done";

/// Test-only trigger: notifies `DONE_CHANNEL` with the final state when a task reaches a terminal
/// state, so the test waits on the queue's own committed state change instead of a timer. A
/// failed or cancelled task also ends the wait, so a broken job fails the test instead of
/// hanging it.
const DONE_TRIGGER: &str = r#"
CREATE FUNCTION public.test_task_done() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_notify('talvoro_test_task_done', NEW.task_queue_name || ':' || NEW.state::text);
  RETURN NEW;
END $$;
CREATE TRIGGER test_task_done AFTER UPDATE OF state ON underway.task
  FOR EACH ROW WHEN (NEW.state IN ('succeeded', 'failed', 'cancelled'))
  EXECUTE FUNCTION public.test_task_done();
"#;

#[tokio::test]
async fn noop_job_completes_on_a_worker_and_the_worker_stops_cleanly() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    sqlx::raw_sql(DONE_TRIGGER)
        .execute(&pool)
        .await
        .expect("install the completion trigger");
    let mut done = PgListener::connect_with(&pool).await.expect("listener");
    done.listen(DONE_CHANNEL).await.expect("listen");

    let workers = Workers::start(pool.clone(), ats_core::testing::digest_keys())
        .await
        .expect("start workers");
    // Another queue's job finishes first, as a scheduled job can: the wait passes over it.
    sqlx::query("SELECT pg_notify($1, 'other.queue:succeeded')")
        .bind(DONE_CHANNEL)
        .execute(&pool)
        .await
        .expect("send another queue's notification");
    workers.noop().enqueue(&Noop {}).await.expect("enqueue");

    let done = common::done_of(&mut done, NOOP_JOB).await;
    assert_eq!(done, format!("{NOOP_JOB}:succeeded"));
    let succeeded: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task WHERE task_queue_name = $1 AND state = 'succeeded'",
    )
    .bind(NOOP_JOB)
    .fetch_one(&pool)
    .await
    .expect("count succeeded tasks");
    assert_eq!(succeeded, 1);

    workers
        .shutdown()
        .await
        .expect("workers stop without error");
    pool.close().await;
}

#[tokio::test]
async fn workers_refuse_a_key_checked_against_a_different_database() {
    use ats_core::candidates::identity::{DigestKeys, KEY_VARIABLE, KeyError};

    let source = TestDatabase::create().await;
    let source_pool = db::connect(&source.settings())
        .await
        .expect("connect source");
    db::migrate(&source_pool).await.expect("migrate source");
    let keys = DigestKeys::load_with(&source_pool, |name| {
        (name == KEY_VARIABLE).then(|| ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned())
    })
    .await
    .expect("check source key");
    source_pool.close().await;

    let target = TestDatabase::create().await;
    let pool = db::connect(&target.settings())
        .await
        .expect("connect target");
    db::migrate(&pool).await.expect("migrate target");
    let target_keys = DigestKeys::load_with(&pool, |name| {
        (name == KEY_VARIABLE).then(|| "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=".to_owned())
    })
    .await
    .expect("check target key");

    let error = match Workers::start(pool.clone(), keys.clone()).await {
        Ok(workers) => {
            workers.shutdown().await.expect("stop workers");
            panic!("workers started with a different database's key");
        }
        Err(error) => error,
    };
    assert!(
        matches!(
            error,
            ats_workers::WorkerError::IdentityKey(KeyError::Mismatch)
        ),
        "{error:?}"
    );
    let mut settings = ats_workers::WorkerSettings::new(target_keys);
    settings.notice_dispatcher = Some(ats_core::privacy::notice::Dispatcher {
        pool: source_pool,
        keys,
        sender: std::sync::Arc::new(ats_core::email::RecordingEmailSender::default()),
        clock: settings.clock.clone(),
        public_origin: "https://ats.veytor.test".to_owned(),
        trusted_origins: Vec::new(),
        recovery_origin: None,
    });
    let error = match Workers::start_with(pool.clone(), settings).await {
        Ok(workers) => {
            workers.shutdown().await.expect("stop workers");
            panic!("the notice dispatcher started with a different database's key");
        }
        Err(error) => error,
    };
    assert!(matches!(
        error,
        ats_workers::WorkerError::IdentityKey(KeyError::Mismatch)
    ));
    let queues: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task_queue")
        .fetch_one(&pool)
        .await
        .expect("count queues");
    assert_eq!(queues, 0, "the key is checked before queue registration");
    pool.close().await;
}
