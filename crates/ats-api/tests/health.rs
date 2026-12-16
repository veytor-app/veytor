//! `/healthz` and `/readyz` (spec §5.2).

mod common;

use std::time::{Duration, Instant};

use ats_api::app::{self, AppState, LayerConfig};
use ats_api::health::ReadinessConfig;
use ats_core::db;
use ats_core::testing::TestDatabase;
use common::get;
use serde_json::json;

fn assert_no_driver_details(text: &str) {
    for leak in [
        "127.0.0.1",
        "localhost",
        "leaky_user_name",
        "leaky-password",
        "leaky_database",
        "refused",
        "timed out",
        "error",
    ] {
        assert!(
            !text.to_lowercase().contains(leak),
            "503 body leaks {leak:?}: {text}"
        );
    }
}

#[tokio::test]
async fn healthz_is_ok_while_the_database_is_down() {
    let router = app::router(
        common::state(common::unreachable_pool()),
        LayerConfig::default(),
    );
    let response = get(&router, "/healthz").await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json(), json!({ "status": "ok" }));
}

#[tokio::test]
async fn readyz_passes_on_a_migrated_database() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let router = app::router(
        AppState::new(pool.clone(), ats_core::testing::digest_keys()),
        LayerConfig::default(),
    );

    let response = get(&router, "/readyz").await;

    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(
        response.json(),
        json!({
            "status": "ready",
            "checks": [
                { "name": "database", "status": "pass" },
                { "name": "migrations", "status": "pass" },
            ],
        })
    );
    pool.close().await;
}

#[tokio::test]
async fn readyz_fails_migrations_on_an_unmigrated_database() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    let router = app::router(
        AppState::new(pool.clone(), ats_core::testing::digest_keys()),
        LayerConfig::default(),
    );

    let response = get(&router, "/readyz").await;

    response.assert_problem("urn:talvoro:problem:not-ready", "Not Ready", 503, "/readyz");
    assert_eq!(
        response.json()["checks"],
        json!([
            { "name": "database", "status": "pass" },
            { "name": "migrations", "status": "fail" },
        ])
    );
    pool.close().await;
}

#[tokio::test]
async fn readyz_is_not_ready_without_driver_details_when_the_database_is_unreachable() {
    let router = app::router(
        common::state(common::unreachable_pool()),
        LayerConfig::default(),
    );

    let response = get(&router, "/readyz").await;

    response.assert_problem("urn:talvoro:problem:not-ready", "Not Ready", 503, "/readyz");
    let checks = response.json()["checks"].clone();
    assert_eq!(checks[0], json!({ "name": "database", "status": "fail" }));
    assert_no_driver_details(&response.text);
}

#[tokio::test]
async fn readyz_answers_in_time_when_the_database_accepts_but_never_responds() {
    // A listener that accepts connections and never sends a byte.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = silent.local_addr().expect("addr").port();
    let holder = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            held.push(socket);
        }
    });
    let mut state = AppState::new(common::lazy_pool(port), ats_core::testing::digest_keys());
    state.readiness = ReadinessConfig {
        database_timeout: Duration::from_millis(200),
        migrations_timeout: Duration::from_millis(200),
        storage_timeout: Duration::from_millis(200),
    };
    let router = app::router(state, LayerConfig::default());

    let started = Instant::now();
    let response = get(&router, "/readyz").await;
    let elapsed = started.elapsed();

    response.assert_problem("urn:talvoro:problem:not-ready", "Not Ready", 503, "/readyz");
    assert_eq!(
        response.json()["checks"],
        json!([
            { "name": "database", "status": "fail" },
            { "name": "migrations", "status": "fail" },
        ])
    );
    assert_no_driver_details(&response.text);
    // The checks run concurrently, so the answer comes after one timeout, not the sum, and
    // long before the pool's 5 s acquire timeout.
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    holder.abort();
}
