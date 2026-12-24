//! `/healthz` and `/readyz` (spec §5.2).

mod common;

use std::borrow::Cow;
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
async fn readyz_requires_the_approval_migration_when_upgrading_from_the_previous_schema() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    // The upgrade starts after the invitation address-history index on main.
    const PREVIOUS_SCHEMA_VERSION: i64 = 20261222000000;
    let previous = sqlx::migrate::Migrator {
        migrations: Cow::Owned(
            db::MIGRATOR
                .iter()
                .filter(|migration| {
                    migration.version <= PREVIOUS_SCHEMA_VERSION
                        && migration.description != "job approvals"
                })
                .cloned()
                .collect(),
        ),
        ..sqlx::migrate::Migrator::DEFAULT
    };
    previous
        .run(&pool)
        .await
        .expect("apply previous migrations");
    assert_eq!(
        db::latest_applied_version(&pool).await.unwrap(),
        Some(PREVIOUS_SCHEMA_VERSION)
    );
    let router = app::router(common::state(pool.clone()), LayerConfig::default());

    let before = get(&router, "/readyz").await;
    before.assert_problem("urn:talvoro:problem:not-ready", "Not Ready", 503, "/readyz");
    assert_eq!(
        before.json()["checks"][1],
        json!({ "name": "migrations", "status": "fail" })
    );

    db::migrate(&pool).await.expect("upgrade the database");
    let approvals_exist: bool =
        sqlx::query_scalar("SELECT to_regclass('public.job_approvals') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(approvals_exist);
    assert_eq!(get(&router, "/readyz").await.status, 200);
    pool.close().await;
}

/// A branch can merge a migration that sorts before ones already applied: the newest applied
/// version then matches while a table is still missing.
#[tokio::test]
async fn readyz_fails_on_a_database_with_a_gap_below_its_newest_migration() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    // No later migration builds on this one, so every other migration applies without it.
    const SKIPPED_VERSION: i64 = 20261230000200;
    assert!(SKIPPED_VERSION < db::latest_embedded_version());
    let gapped = sqlx::migrate::Migrator {
        migrations: Cow::Owned(
            db::MIGRATOR
                .iter()
                .filter(|migration| migration.version != SKIPPED_VERSION)
                .cloned()
                .collect(),
        ),
        ..sqlx::migrate::Migrator::DEFAULT
    };
    gapped
        .run(&pool)
        .await
        .expect("apply all but one migration");
    assert_eq!(
        db::latest_applied_version(&pool).await.unwrap(),
        Some(db::latest_embedded_version())
    );
    let router = app::router(common::state(pool.clone()), LayerConfig::default());

    let before = get(&router, "/readyz").await;
    before.assert_problem("urn:talvoro:problem:not-ready", "Not Ready", 503, "/readyz");
    assert_eq!(
        before.json()["checks"][1],
        json!({ "name": "migrations", "status": "fail" })
    );

    db::migrate(&pool)
        .await
        .expect("apply the missing migration");
    assert_eq!(get(&router, "/readyz").await.status, 200);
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
