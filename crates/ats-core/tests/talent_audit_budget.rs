//! The organization's budget of talent ranking rows (ADR 0012 section 3) on a real PostgreSQL
//! database: two windows, all or nothing, shared by every process of the database.

use std::time::Duration;

use ats_core::db;
use ats_core::ids::OrganizationId;
use ats_core::talent::audit_budget::reserve;
use ats_core::testing::TestDatabase;
use jiff::Timestamp;
use sqlx::PgPool;
use sqlx::migrate::Migrator;

fn at(second: u32) -> Timestamp {
    format!("2026-12-07T09:00:{second:02}Z").parse().unwrap()
}

async fn database() -> (TestDatabase, PgPool) {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.expect("connect");
    Migrator::new(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../migrations"
    )))
    .await
    .expect("migrations")
    .run(&pool)
    .await
    .expect("migrate");
    (db, pool)
}

#[tokio::test]
async fn ten_seconds_hold_a_quarter_of_the_minute_and_a_refusal_spends_nothing() {
    let (_db, pool) = database().await;
    let org = OrganizationId::new();
    let take = async |rows, second| {
        reserve(&pool, org, rows, 200, at(second))
            .await
            .expect("reserve")
    };

    assert_eq!(take(50, 1).await, Ok(()));
    // The 10-second window is full: it ends at :10.
    assert_eq!(take(1, 4).await, Err(Duration::from_secs(6)));
    for second in [10, 20, 30] {
        assert_eq!(take(50, second).await, Ok(()));
    }
    // The minute is full, though the 10-second window of :40 is empty.
    assert_eq!(take(1, 40).await, Err(Duration::from_secs(20)));
    // Another organization has its own budget.
    assert_eq!(
        reserve(&pool, OrganizationId::new(), 50, 200, at(40))
            .await
            .unwrap(),
        Ok(())
    );
}

#[tokio::test]
async fn a_weight_over_the_limit_is_refused_on_a_new_window_and_leaves_it_usable() {
    let (_db, pool) = database().await;
    let org = OrganizationId::new();

    let refused = reserve(&pool, org, 51, 200, at(0)).await.unwrap();
    assert_eq!(refused, Err(Duration::from_secs(10)));
    // Neither window kept any of it: the whole quarter is still there.
    assert_eq!(reserve(&pool, org, 50, 200, at(0)).await.unwrap(), Ok(()));
}

#[tokio::test]
async fn processes_that_share_the_database_never_admit_more_than_the_limit() {
    let (db, pool) = database().await;
    let other = db::connect(&db.settings()).await.expect("connect");
    let org = OrganizationId::new();

    let takes = (0..20).map(|index| {
        let pool = if index % 2 == 0 { &pool } else { &other };
        reserve(pool, org, 7, 200, at(0))
    });
    let admitted = futures_util::future::join_all(takes)
        .await
        .into_iter()
        .filter(|taken| matches!(taken, Ok(Ok(()))))
        .count();

    // 50 rows in the 10-second window hold seven reservations of 7.
    assert_eq!(admitted, 7);
}
