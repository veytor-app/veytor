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
