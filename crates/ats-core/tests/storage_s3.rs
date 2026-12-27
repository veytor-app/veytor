//! The object store contract on [`S3ObjectStore`], against the loopback S3 test server in
//! `S3_ENDPOINT`, in exactly the bucket `S3_BUCKET`, each test under its own key prefix
//! (spec §6 S3). Without `S3_ENDPOINT` these tests fail with a message naming it.

mod storage_support;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::storage::{
    ContentKind, DEFAULT_MAX_OBJECT_BYTES, ObjectStore, S3ObjectStore, S3Settings, StorageError,
};
use ats_core::testing::s3::S3TestPrefix;
use jiff::Timestamp;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use storage_support::*;

/// Each case is one round trip to the test server, so fewer than on the local backend.
const CASES: u32 = 48;

/// A plain HTTP client, as a browser would fetch the signed URL.
async fn fetch(url: &str) -> (u16, Option<String>, Option<String>, Vec<u8>) {
    let response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .expect("fetch the signed URL");
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
    };
    let (status, content_type, disposition) = (
        response.status().as_u16(),
        header("content-type"),
        header("content-disposition"),
    );
    (
        status,
        content_type,
        disposition,
        response.bytes().await.unwrap().to_vec(),
    )
}

/// Literal values: a download is named after its content kind and nothing else (spec §5.5).
fn expected_disposition(kind: ContentKind) -> &'static str {
    match kind {
        ContentKind::Pdf => r#"attachment; filename="document.pdf""#,
        ContentKind::Docx => r#"attachment; filename="document.docx""#,
        ContentKind::Png => r#"attachment; filename="document.png""#,
        ContentKind::Jpeg => r#"attachment; filename="document.jpg""#,
        ContentKind::Ogg => r#"attachment; filename="document.ogg""#,
    }
}

#[tokio::test]
async fn ac1_accepts_each_sample() {
    accepts_each_sample(&Backend::s3(DEFAULT_MAX_OBJECT_BYTES)).await;
}

#[test]
fn ac2_content_without_a_supported_signature_is_unsupported_and_nothing_is_stored() {
    let runtime = runtime();
    let backend = Backend::s3(DEFAULT_MAX_OBJECT_BYTES);
    let strategy = (prop::collection::vec(any::<u8>(), 1..2048), kind())
        .prop_filter("starts with a supported signature", |(bytes, _)| {
            !SIGNATURES.iter().any(|s| bytes.starts_with(s))
        });
    TestRunner::new(Config::with_cases(CASES))
        .run(&strategy, |(bytes, declared)| {
            runtime.block_on(unsupported_content_is_rejected(&backend, bytes, declared))
        })
        .unwrap();
}

#[test]
fn ac3_changing_a_signature_byte_is_rejected_and_nothing_is_stored() {
    let runtime = runtime();
    let backend = Backend::s3(DEFAULT_MAX_OBJECT_BYTES);
    let strategy = (
        prop::sample::select(SAMPLES.to_vec()),
        any::<prop::sample::Index>(),
        any::<u8>(),
    );
    TestRunner::new(Config::with_cases(CASES))
        .run(&strategy, |((kind, sample), index, replacement)| {
            let index = index.index(signature_len(kind));
            runtime.block_on(a_changed_signature_byte_is_rejected(
                &backend,
                kind,
                sample,
                index,
                replacement,
            ))
        })
        .unwrap();
}

#[test]
fn ac4_a_sample_of_another_kind_is_a_mismatch_and_nothing_is_stored() {
    let runtime = runtime();
    let backend = Backend::s3(DEFAULT_MAX_OBJECT_BYTES);
    TestRunner::new(Config::with_cases(CASES))
        .run(&(kind(), kind()), |(declared, actual)| {
            runtime.block_on(a_declared_kind_that_differs_is_a_mismatch(
                &backend, declared, actual,
            ))
        })
        .unwrap();
}

#[tokio::test]
async fn ac5_xlsx_docm_zip_empty_and_oversized_files_are_rejected() {
    other_files_are_rejected(&Backend::s3(AC5_LIMIT)).await;
}

#[tokio::test]
async fn ac7_an_existing_key_is_never_overwritten() {
    an_existing_key_is_never_overwritten(&Backend::s3(DEFAULT_MAX_OBJECT_BYTES)).await;
}

#[tokio::test]
async fn missing_objects_and_out_of_range_ttls() {
    missing_objects_and_bad_ttls(&Backend::s3(DEFAULT_MAX_OBJECT_BYTES)).await;
}

#[tokio::test]
async fn ac9_put_head_get_and_a_signed_url_return_the_same_bytes() {
    let backend = Backend::s3(DEFAULT_MAX_OBJECT_BYTES);
    for (kind, sample) in SAMPLES {
        let key = backend.unique_key();
        let stored = backend.store().put(&key, sample, kind).await.expect("put");
        assert_eq!(backend.store().head(&key).await.expect("head"), stored);
        assert_eq!(backend.store().get(&key).await.expect("get").bytes, sample);

        let before = Timestamp::now();
        let signed = backend
            .store()
            .signed_download_url(&key, Duration::from_secs(300))
            .await
            .expect("signed url");
        assert!(signed.expires_at >= before + jiff::SignedDuration::from_secs(300));
        assert!(signed.expires_at <= Timestamp::now() + jiff::SignedDuration::from_secs(300));

        let (status, content_type, disposition, body) = fetch(&signed.url).await;
        assert_eq!(status, 200, "{kind}");
        assert_eq!(content_type.as_deref(), Some(kind.media_type()), "{kind}");
        assert_eq!(
            disposition.as_deref(),
            Some(expected_disposition(kind)),
            "{kind}"
        );
        assert_eq!(body, sample, "{kind}");
    }
}

#[tokio::test]
async fn a_signed_url_reads_exactly_one_object() {
    let backend = Backend::s3(DEFAULT_MAX_OBJECT_BYTES);
    let key = backend.unique_key();
    let other = backend.unique_key();
    backend
        .store()
        .put(&key, PDF, ContentKind::Pdf)
        .await
        .unwrap();
    backend
        .store()
        .put(&other, PNG, ContentKind::Png)
        .await
        .unwrap();
    let signed = backend
        .store()
        .signed_download_url(&key, Duration::from_secs(60))
        .await
        .unwrap();
    let swapped = signed.url.replace(key.as_str(), other.as_str());
    assert_ne!(swapped, signed.url);
    let (status, _, _, body) = fetch(&swapped).await;
    assert_eq!(status, 403);
    assert_ne!(body, PNG);
    let forced_type = signed.url.replace(
        "response-content-type=application%2Fpdf",
        "response-content-type=text%2Fhtml",
    );
    assert_ne!(forced_type, signed.url);
    assert_eq!(
        fetch(&forced_type).await.0,
        403,
        "the forced headers are signed"
    );
}

#[tokio::test]
async fn ac10_a_url_signed_two_hours_ago_for_one_hour_is_refused() {
    let past = Timestamp::now() - jiff::SignedDuration::from_hours(2);
    let backend =
        Backend::s3_with_clock(DEFAULT_MAX_OBJECT_BYTES, Arc::new(ManualClock::new(past)));
    let key = backend.unique_key();
    backend
        .store()
        .put(&key, PDF, ContentKind::Pdf)
        .await
        .expect("put");
    let signed = backend
        .store()
        .signed_download_url(&key, Duration::from_secs(3600))
        .await
        .expect("signed url");
    assert_eq!(
        signed.expires_at,
        past + jiff::SignedDuration::from_hours(1)
    );

    let (status, _, _, body) = fetch(&signed.url).await;
    assert_eq!(status, 403, "the store refuses an expired URL");
    assert_ne!(body, PDF);
}

#[tokio::test]
async fn ac11_delete_permanently_removes_every_version_and_delete_marker() {
    let backend = Backend::s3(DEFAULT_MAX_OBJECT_BYTES);
    let Backend::S3 { prefix, .. } = &backend else {
        unreachable!()
    };
    let (_, url) = delete_permanently_erases_the_object(&backend).await;
    let (status, _, _, body) = fetch(&url).await;
    assert_ne!(
        status, 200,
        "a URL signed before the delete no longer works"
    );
    assert_ne!(body, JPEG);

    // A key with several versions and delete markers on the versioned bucket.
    let key = backend.unique_key();
    backend
        .store()
        .put(&key, PDF, ContentKind::Pdf)
        .await
        .unwrap();
    assert_eq!(prefix.put_raw(&key, PNG).await, 200);
    assert_eq!(prefix.delete_raw(&key).await, 204);
    assert_eq!(prefix.put_raw(&key, JPEG).await, 200);
    assert_eq!(prefix.delete_raw(&key).await, 204);
    assert_eq!(
        backend.stored_for(&key).await.len(),
        5,
        "3 versions, 2 markers"
    );
    // A neighbour whose key starts with this key keeps its object.
    let neighbour = prefix.key(
        "resumes",
        &format!("{}x", key.as_str().rsplit('/').next().unwrap()),
    );
    backend
        .store()
        .put(&neighbour, OGG, ContentKind::Ogg)
        .await
        .unwrap();

    backend
        .store()
        .delete_permanently(&key)
        .await
        .expect("delete");

    assert_eq!(backend.stored_for(&key).await, Vec::<String>::new());
    assert_eq!(
        backend.store().head(&key).await,
        Err(StorageError::NotFound)
    );
    assert_eq!(
        backend
            .store()
            .get(&neighbour)
            .await
            .expect("neighbour")
            .bytes,
        OGG
    );
    backend
        .store()
        .delete_permanently(&key)
        .await
        .expect("again");
}

fn unreachable_settings(base: S3Settings) -> S3Settings {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    S3Settings {
        endpoint: format!("http://127.0.0.1:{port}"),
        ..base
    }
}

#[tokio::test]
async fn ac12_check_ready_passes_on_the_bucket_and_fails_when_it_is_unreachable() {
    let backend = Backend::s3(DEFAULT_MAX_OBJECT_BYTES);
    let Backend::S3 { prefix, .. } = &backend else {
        unreachable!()
    };
    backend.store().check_ready().await.expect("ready");

    let down = S3ObjectStore::new(
        unreachable_settings(prefix.settings()),
        DEFAULT_MAX_OBJECT_BYTES,
        Arc::new(ats_core::ai::SystemClock),
    )
    .unwrap();
    let result = down.check_ready().await;
    assert!(
        matches!(result, Err(StorageError::Backend(_))),
        "{result:?}"
    );
    assert_eq!(
        result.unwrap_err().to_string(),
        "the storage backend failed"
    );

    let wrong_secret = S3ObjectStore::new(
        S3Settings {
            secret_access_key: ats_core::secret::Secret::new("wrong".to_owned()),
            ..prefix.settings()
        },
        DEFAULT_MAX_OBJECT_BYTES,
        Arc::new(ats_core::ai::SystemClock),
    )
    .unwrap();
    assert!(wrong_secret.check_ready().await.is_err());
}

#[tokio::test]
async fn ac13_a_dropped_prefix_leaves_no_version_behind() {
    let keeper = S3TestPrefix::new();
    let prefix = S3TestPrefix::new();
    let name = prefix.prefix();
    let organization_id = prefix.organization_id();
    let store = S3ObjectStore::new(
        prefix.settings(),
        DEFAULT_MAX_OBJECT_BYTES,
        Arc::new(ats_core::ai::SystemClock),
    )
    .unwrap();
    let key = prefix.key("resumes", "a");
    store.put(&key, PDF, ContentKind::Pdf).await.unwrap();
    assert_eq!(prefix.delete_raw(&key).await, 204);
    assert_eq!(keeper.versions_under(&name).await.len(), 2);

    drop(prefix);

    assert_eq!(keeper.versions_under(&name).await, Vec::new());
    // Every key a test creates is under its own organization's prefix.
    assert!(key.belongs_to(organization_id));
    assert!(name.starts_with("orgs/"));
}

/// Set in the child process of
/// [`two_processes_with_live_prefixes_never_erase_each_others_objects`].
const CHILD_ROLE: &str = "VEYTOR_S3_PREFIX_CHILD";
/// The line on which the child names its prefix.
const CHILD_PREFIX: &str = "child prefix: ";

/// Under one process per test, many processes share the test bucket. A prefix dropped in one
/// process, also the last live one there, erases only its own versions: never the bucket, and
/// never another process's objects.
#[test]
fn two_processes_with_live_prefixes_never_erase_each_others_objects() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    let runtime = runtime();
    if std::env::var_os(CHILD_ROLE).is_some() {
        // The child: one live prefix with one object, kept until the parent says so.
        let prefix = S3TestPrefix::new();
        let key = prefix.key("resumes", "child");
        assert_eq!(runtime.block_on(prefix.put_raw(&key, PDF)), 200);
        println!("{CHILD_PREFIX}{}", prefix.prefix());
        std::io::stdout().flush().unwrap();
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        drop(prefix);
        return;
    }

    let parent = S3TestPrefix::new();
    let parent_name = parent.prefix();
    let parent_key = parent.key("resumes", "parent");
    assert_eq!(runtime.block_on(parent.put_raw(&parent_key, PDF)), 200);

    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "two_processes_with_live_prefixes_never_erase_each_others_objects",
            "--nocapture",
        ])
        .env(CHILD_ROLE, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the child test process");
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let child_name = lines
        .by_ref()
        .find_map(|line| {
            line.ok()?
                .split_once(CHILD_PREFIX)
                .map(|(_, name)| name.trim().to_owned())
        })
        .expect("the child names its prefix");

    // The last live prefix of the parent drops while the child's is alive.
    drop(parent);
    let keeper = S3TestPrefix::new();
    assert_eq!(
        runtime.block_on(keeper.versions_under(&child_name)).len(),
        1,
        "the parent's drop erased the child's object"
    );
    assert_eq!(
        runtime.block_on(keeper.versions_under(&parent_name)),
        Vec::new()
    );
    let keeper_key = keeper.key("resumes", "keeper");
    assert_eq!(runtime.block_on(keeper.put_raw(&keeper_key, PDF)), 200);

    // The last live prefix of the child drops while the parent's is alive.
    writeln!(child.stdin.take().unwrap(), "drop").unwrap();
    lines.for_each(drop);
    assert!(child.wait().unwrap().success(), "the child process failed");
    assert_eq!(
        runtime.block_on(keeper.versions()).len(),
        1,
        "the child's drop erased the parent's object"
    );
    assert_eq!(
        runtime.block_on(keeper.versions_under(&child_name)),
        Vec::new()
    );
}
