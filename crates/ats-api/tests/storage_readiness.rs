//! `/readyz` with object storage configured (spec §5.2, §6 S3 AC 12): a `storage` check next
//! to `database` and `migrations`, which fails with fixed text when the bucket or the root
//! directory is unavailable.

mod common;

use std::sync::Arc;

use ats_api::app::{self, AppState, LayerConfig};
use ats_core::ai::SystemClock;
use ats_core::db;
use ats_core::secret::Secret;
use ats_core::storage::{
    ConfiguredStore, DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore, S3ObjectStore, S3Settings,
};
use ats_core::testing::TestDatabase;
use ats_core::testing::s3::S3TestPrefix;
use common::get;
use serde_json::json;

fn local(root: std::path::PathBuf) -> ConfiguredStore {
    ConfiguredStore::Local(Arc::new(LocalFsObjectStore::new(
        root,
        Secret::new(b"api-test-signing-key-0123456789abcdef".to_vec()),
        DEFAULT_MAX_OBJECT_BYTES,
        Arc::new(SystemClock),
    )))
}

fn s3(settings: S3Settings) -> ConfiguredStore {
    ConfiguredStore::S3(Arc::new(
        S3ObjectStore::new(settings, DEFAULT_MAX_OBJECT_BYTES, Arc::new(SystemClock)).unwrap(),
    ))
}

/// A loopback port where nothing listens.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

async fn ready_checks(storage: ConfiguredStore) -> (u16, serde_json::Value, String) {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let router = app::router(
        AppState::new(pool.clone(), ats_core::testing::digest_keys()).with_storage(storage),
        LayerConfig::default(),
    );
    let response = get(&router, "/readyz").await;
    pool.close().await;
    (response.status.as_u16(), response.json(), response.text)
}

fn assert_storage_failed(status: &u16, body: &serde_json::Value, text: &str, leaks: &[&str]) {
    assert_eq!(*status, 503, "{text}");
    assert_eq!(body["type"], "urn:talvoro:problem:not-ready", "{text}");
    assert_eq!(
        body["checks"],
        json!([
            { "name": "database", "status": "pass" },
            { "name": "migrations", "status": "pass" },
            { "name": "storage", "status": "fail" },
        ])
    );
    for leak in leaks {
        assert!(!text.contains(leak), "503 body leaks {leak:?}: {text}");
    }
}

#[tokio::test]
async fn a_reachable_root_directory_is_ready() {
    let dir = tempfile::tempdir().unwrap();
    let (status, body, text) = ready_checks(local(dir.path().to_path_buf())).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        body,
        json!({
            "status": "ready",
            "checks": [
                { "name": "database", "status": "pass" },
                { "name": "migrations", "status": "pass" },
                { "name": "storage", "status": "pass" },
            ],
        })
    );
}

#[tokio::test]
async fn a_missing_root_directory_fails_the_storage_check() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("planted-missing-root");
    let (status, body, text) = ready_checks(local(root)).await;
    assert_storage_failed(
        &status,
        &body,
        &text,
        &["planted-missing-root", "/tmp", "error"],
    );
}

#[tokio::test]
async fn the_test_bucket_is_ready() {
    let prefix = S3TestPrefix::new();
    let (status, body, text) = ready_checks(s3(prefix.settings())).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(
        body["checks"][2],
        json!({ "name": "storage", "status": "pass" })
    );
}

#[tokio::test]
async fn an_unreachable_bucket_fails_the_storage_check() {
    let prefix = S3TestPrefix::new();
    let settings = S3Settings {
        endpoint: format!("http://127.0.0.1:{}", closed_port()),
        ..prefix.settings()
    };
    let bucket = settings.bucket.clone();
    let endpoint = settings.endpoint.clone();
    let (status, body, text) = ready_checks(s3(settings)).await;
    assert_storage_failed(
        &status,
        &body,
        &text,
        &[&bucket, &endpoint, "127.0.0.1", "refused", "error"],
    );
}
