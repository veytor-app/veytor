//! `GET /v1/files/{token}`: downloads through local signed URLs (spec §5.5, §6 S3 AC 10, 11).

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_api::app::{self, AppState, LayerConfig};
use ats_core::ai::ManualClock;
use ats_core::secret::Secret;
use ats_core::storage::{
    ConfiguredStore, ContentKind, DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore, ObjectKey,
    ObjectStore, S3ObjectStore, S3Settings,
};
use axum::Router;
use common::{TestResponse, get};
use jiff::Timestamp;
use uuid::Uuid;

const PDF: &[u8] = include_bytes!("../../ats-core/tests/fixtures/storage/sample.pdf");
const PNG: &[u8] = include_bytes!("../../ats-core/tests/fixtures/storage/sample.png");
const DOCX: &[u8] = include_bytes!("../../ats-core/tests/fixtures/storage/sample.docx");
const JPEG: &[u8] = include_bytes!("../../ats-core/tests/fixtures/storage/sample.jpg");
const OGG: &[u8] = include_bytes!("../../ats-core/tests/fixtures/storage/sample.ogg");

struct Local {
    _dir: tempfile::TempDir,
    clock: Arc<ManualClock>,
    store: Arc<LocalFsObjectStore>,
    router: Router,
}

fn local() -> Local {
    let dir = tempfile::tempdir().expect("temp dir");
    let clock = Arc::new(ManualClock::new(
        Timestamp::from_second(1_800_000_000).unwrap(),
    ));
    let store = Arc::new(LocalFsObjectStore::new(
        dir.path().to_path_buf(),
        Secret::new(b"api-test-signing-key-0123456789abcdef".to_vec()),
        DEFAULT_MAX_OBJECT_BYTES,
        clock.clone(),
    ));
    let state = common::state(common::unreachable_pool())
        .with_storage(ConfiguredStore::Local(store.clone()));
    Local {
        _dir: dir,
        clock,
        store,
        router: app::router(state, LayerConfig::default()),
    }
}

fn key() -> ObjectKey {
    ObjectKey::for_organization(Uuid::new_v4(), "resumes", &Uuid::new_v4().to_string()).unwrap()
}

async fn put_and_sign(local: &Local, bytes: &[u8], kind: ContentKind) -> (ObjectKey, String) {
    let key = key();
    local.store.put(&key, bytes, kind).await.expect("put");
    let url = local
        .store
        .signed_download_url(&key, Duration::from_secs(600))
        .await
        .expect("signed url")
        .url;
    (key, url)
}

/// Asserts the one `404` every refused token gets.
fn assert_not_found(response: &TestResponse, path: &str) {
    response.assert_problem("urn:talvoro:problem:not-found", "Not Found", 404, path);
    let body = response.json();
    assert_eq!(body["detail"], "The requested resource does not exist.");
    let keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        ["detail", "instance", "status", "title", "trace_id", "type"]
    );
    assert!(response.headers.get("content-disposition").is_none());
}

/// A download with a binary body.
async fn download(router: &Router, url: &str) -> (u16, axum::http::HeaderMap, Vec<u8>) {
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let response = router
        .clone()
        .oneshot(
            axum::http::Request::get(url)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, body.to_vec())
}

#[tokio::test]
async fn a_signed_url_downloads_the_stored_bytes_as_an_attachment() {
    let local = local();
    for (bytes, kind, file_name) in [
        (PDF, ContentKind::Pdf, "document.pdf"),
        (PNG, ContentKind::Png, "document.png"),
        (DOCX, ContentKind::Docx, "document.docx"),
        (JPEG, ContentKind::Jpeg, "document.jpg"),
        (OGG, ContentKind::Ogg, "document.ogg"),
    ] {
        let (_, url) = put_and_sign(&local, bytes, kind).await;
        assert!(url.starts_with("/v1/files/"), "{url}");

        let (status, headers, body) = download(&local.router, &url).await;

        assert_eq!(status, 200);
        let header = |name: &str| headers[name].to_str().unwrap().to_owned();
        assert_eq!(header("content-type"), kind.media_type());
        assert_eq!(
            header("content-disposition"),
            format!("attachment; filename=\"{file_name}\"")
        );
        assert_eq!(header("cache-control"), "private, no-store");
        assert_eq!(header("x-content-type-options"), "nosniff");
        assert_eq!(body, bytes, "{kind}");
    }
}

#[tokio::test]
async fn expired_tampered_unknown_and_malformed_tokens_get_the_same_404() {
    let local = local();
    let (_, url) = put_and_sign(&local, PDF, ContentKind::Pdf).await;
    let token = url.strip_prefix("/v1/files/").unwrap();
    let mut flipped = token.as_bytes().to_vec();
    let last = flipped.len() - 1;
    flipped[last] = if flipped[last] == b'A' { b'B' } else { b'A' };
    let flipped = String::from_utf8(flipped).unwrap();

    for path in [
        format!("/v1/files/{flipped}"),
        format!("/v1/files/{}", token.replacen("v1.", "v2.", 1)),
        "/v1/files/unknown".to_owned(),
        "/v1/files/%ZZ".to_owned(),
        format!("/v1/files/{}", "A".repeat(4096)),
    ] {
        assert_not_found(&get(&local.router, &path).await, &path);
    }

    // The genuine token still works, until the store's clock passes its expiry.
    assert_eq!(download(&local.router, &url).await.0, 200);
    local.clock.advance(Duration::from_secs(600));
    assert_not_found(&get(&local.router, &url).await, &url);
}

#[tokio::test]
async fn a_url_signed_before_an_erasure_no_longer_downloads() {
    let local = local();
    let (key, url) = put_and_sign(&local, PDF, ContentKind::Pdf).await;
    assert_eq!(download(&local.router, &url).await.0, 200);

    local.store.delete_permanently(&key).await.expect("delete");

    assert_not_found(&get(&local.router, &url).await, &url);
}

#[tokio::test]
async fn without_storage_the_route_is_unavailable() {
    let router = app::router(
        common::state(common::unreachable_pool()),
        LayerConfig::default(),
    );
    let response = get(&router, "/v1/files/anything").await;
    response.assert_problem(
        "urn:talvoro:problem:service-unavailable",
        "Service Unavailable",
        503,
        "/v1/files/anything",
    );
}

#[tokio::test]
async fn an_s3_deployment_serves_no_local_tokens() {
    let local = local();
    let (_, url) = put_and_sign(&local, PDF, ContentKind::Pdf).await;
    let s3 = S3ObjectStore::new(
        S3Settings {
            endpoint: "http://127.0.0.1:9".to_owned(),
            region: "us-east-1".to_owned(),
            bucket: "unused-bucket".to_owned(),
            access_key_id: Secret::new("unused".to_owned()),
            secret_access_key: Secret::new("unused".to_owned()),
            force_path_style: true,
        },
        DEFAULT_MAX_OBJECT_BYTES,
        Arc::new(ats_core::ai::SystemClock),
    )
    .unwrap();
    let state: AppState =
        common::state(common::unreachable_pool()).with_storage(ConfiguredStore::S3(Arc::new(s3)));
    let router = app::router(state, LayerConfig::default());
    assert_not_found(&get(&router, &url).await, &url);
}
