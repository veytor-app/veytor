//! The startup warning while the pools of one API process can open more connections than the
//! database server gives an ordinary role.
//!
//! This test captures logs with a thread-local subscriber, so it has this binary to itself (see
//! `append_only_startup_warning.rs`).

mod common;

use ats_api::app::{ApiConfig, PreparedApi};
use ats_core::testing::TestDatabase;
use common::get;

/// What one process opens beside the API's own pool: the live poller and the workers' pool.
const BESIDE_THE_API_POOL: u32 = 1 + ats_workers::POOL_CONNECTIONS;

/// Starts the API with a pool of `api_connections` and returns what it warned about connections.
async fn warnings_with(test_db: &TestDatabase, api_connections: u32) -> Vec<String> {
    let mut config = ApiConfig::from_lookup(|name| match name {
        "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
        "SPAM_NETWORK_KEY" => Some(ats_core::testing::TEST_SPAM_NETWORK_KEY.to_owned()),
        "SCHEDULING_LINK_KEY" => Some(ats_core::testing::TEST_SCHEDULING_LINK_KEY.to_owned()),
        "TALENT_SEARCH_CURSOR_KEY" => {
            Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
        }
        "DATABASE_URL" => Some(test_db.url()),
        "VEYTOR_MIGRATE_ON_START" => Some("true".to_owned()),
        _ => None,
    })
    .expect("config");
    config.database = test_db.settings();
    config.database.max_connections = api_connections;
    let logs = common::CapturedLogs::default();
    let api = {
        let _guard = logs.install();
        PreparedApi::prepare(&config).await.expect("prepare")
    };
    let response = get(&api.router(), "/readyz").await;
    assert_eq!(response.status, 200, "{}", response.text);
    logs.contents()
        .lines()
        .filter(|line| line.contains("WARN") && line.contains("max_connections"))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn pools_over_the_server_limit_get_one_warning_with_both_numbers() {
    let test_db = TestDatabase::create().await;
    let pool = ats_core::db::connect(&test_db.settings())
        .await
        .expect("connect");
    let available: i32 = sqlx::query_scalar(
        "SELECT current_setting('max_connections')::int
              - current_setting('superuser_reserved_connections')::int
              - COALESCE(current_setting('reserved_connections', true)::int, 0)",
    )
    .fetch_one(&pool)
    .await
    .expect("server settings");
    pool.close().await;
    let available = u32::try_from(available).expect("a positive limit");
    // The largest API pool that still fits, and one connection more.
    let fits = available - BESIDE_THE_API_POOL;

    assert_eq!(warnings_with(&test_db, fits).await, Vec::<String>::new());

    let warnings = warnings_with(&test_db, fits + 1).await;
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let opens = format!("opens={}", available + 1);
    assert!(warnings[0].contains(&opens), "{}", warnings[0]);
    let left = format!("available={available}");
    assert!(warnings[0].contains(&left), "{}", warnings[0]);
}
