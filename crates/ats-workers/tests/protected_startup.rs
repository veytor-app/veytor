//! Protected startup refuses a database that has no verified protected queue installation, and
//! registers no queue when it refuses.

use ats_core::db;
use ats_core::testing::TestDatabase;
use ats_workers::{WorkerError, start_protected};
use uuid::Uuid;

#[tokio::test]
async fn protected_startup_refuses_without_a_ready_installation_and_registers_nothing() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");

    let refused = start_protected(pool.clone(), Uuid::new_v4()).await;
    assert!(matches!(refused, Err(WorkerError::ProtectedStartup(_))));

    let queues: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task_queue")
        .fetch_one(&pool)
        .await
        .expect("count queues");
    assert_eq!(queues, 0);
    pool.close().await;
}
