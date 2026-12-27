//! The vendored batch enqueue writes each row as the single enqueue does (vendor/underway).

use ats_core::db;
use ats_core::testing::TestDatabase;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use underway::To;
use underway::job::Job;
use underway::task::RetryPolicy;

#[derive(Clone, Serialize, Deserialize)]
struct Input {
    n: u32,
}

/// Every column but the row's own identity and times.
async fn row(pool: &PgPool, key: &str) -> Value {
    sqlx::query_scalar(
        "SELECT to_jsonb(t) - 'id' - 'created_at' - 'updated_at' - 'concurrency_key'
             #- '{input,job_id}'
         FROM underway.task t WHERE concurrency_key = $1",
    )
    .bind(key)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_batch_row_is_the_row_of_a_single_enqueue() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let job = Job::builder()
        .step(|_, _: Input| async move { To::done() })
        .retry_policy(RetryPolicy::builder().max_attempts(7).build())
        .name("batch_enqueue")
        .pool(pool.clone())
        .build()
        .await
        .unwrap();

    job.enqueue_if_absent_using(&pool, &Input { n: 1 }, "single")
        .await
        .unwrap();
    let written = job
        .enqueue_if_absent_multi_using(
            &pool,
            &[
                (Input { n: 1 }, "batch".to_owned()),
                (Input { n: 2 }, "single".to_owned()),
                (Input { n: 3 }, "other".to_owned()),
            ],
        )
        .await
        .unwrap();

    assert_eq!(written, 2, "the live key is skipped");
    assert_eq!(row(&pool, "batch").await, row(&pool, "single").await);
    assert_eq!(row(&pool, "other").await["input"]["step_input"]["n"], 3);
    let job_ids: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT input->>'job_id') FROM underway.task")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(job_ids, 3, "each row has its own job run ID");
}

/// Rows and index entries of `underway.task` that the current transaction has read.
const READ: &str = "SELECT sum(pg_stat_get_xact_tuples_returned(r))::bigint FROM (
    SELECT 'underway.task'::regclass::oid
    UNION ALL
    SELECT indexrelid FROM pg_index WHERE indrelid = 'underway.task'::regclass
) AS relations(r)";

#[tokio::test]
async fn the_unstarted_lookup_does_not_read_every_waiting_task() {
    const WAITING: i32 = 20_000;
    const BATCH: u32 = 500;
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let job = Job::builder()
        .step(|_, _: Input| async move { To::done() })
        .name("batch_enqueue")
        .pool(pool.clone())
        .build()
        .await
        .unwrap();
    // The statistics must stay as this test takes them.
    sqlx::query("ALTER TABLE underway.task SET (autovacuum_enabled = false)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("ANALYZE underway.task")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO underway.task (id, task_queue_name, input, concurrency_key)
         SELECT gen_random_uuid(), 'batch_enqueue', '{}', n || ':waiting'
         FROM generate_series(1, $1) AS n",
    )
    .bind(WAITING)
    .execute(&pool)
    .await
    .unwrap();

    for (statistics, save) in [("stale", "a"), ("fresh", "b")] {
        if statistics == "fresh" {
            sqlx::query("ANALYZE underway.task")
                .execute(&pool)
                .await
                .unwrap();
        }
        // Every other child has a waiting task of an older save, which absorbs it.
        let batch: Vec<_> = (0..BATCH)
            .map(|n| {
                let application = if n % 2 == 0 {
                    format!("{}", n + 1)
                } else {
                    format!("{save}{n}")
                };
                (Input { n }, format!("{application}:{save}"))
            })
            .collect();

        let mut tx = pool.begin().await.unwrap();
        let written = job
            .enqueue_unless_unstarted_multi_using(&mut *tx, &batch)
            .await
            .unwrap();
        let read: i64 = sqlx::query_scalar(READ).fetch_one(&mut *tx).await.unwrap();
        tx.rollback().await.unwrap();

        assert_eq!(written, u64::from(BATCH / 2), "{statistics} statistics");
        assert!(
            read <= i64::from(BATCH),
            "{statistics} statistics: {read} rows and index entries read for {BATCH} children"
        );
    }
}
