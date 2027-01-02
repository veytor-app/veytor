//! Interview recording storage on both backends (ADR 0026 A2).

mod storage_support;

use ats_core::storage::{
    ContentKind, ObjectKey, ObjectStore, RangeError, StorageError, WebmTracks, WebmUploadError,
    check_webm_upload, webm_tracks,
};
use futures_util::StreamExt;
use futures_util::stream;
use sha2::{Digest, Sha256};
use storage_support::{Backend, sha256_hex};

const MP4: &[u8] = b"\x00\x00\x00\x10ftypisom\x00\x00\x00\x00";

async fn split_signature_and_inclusive_range(backend: Backend) {
    let key = backend.unique_key();
    let store = backend.store();
    let chunks = MP4.chunks(3).map(|chunk| Ok(chunk.to_vec()));
    let stored = store
        .put_stream(
            &key,
            ContentKind::Mp4,
            MP4.len() as u64,
            Box::pin(stream::iter(chunks)),
        )
        .await
        .expect("stream a recording with a split signature");

    assert_eq!(stored.size_bytes, MP4.len() as u64);
    assert_eq!(stored.sha256, sha256_hex(MP4));
    assert_eq!(store.get_range(&key, 0, 0).await.unwrap(), [0]);
    assert_eq!(store.get_range(&key, 4, 7).await.unwrap(), b"ftyp");
    assert_eq!(store.get_range(&key, 12, 15).await.unwrap(), &MP4[12..]);
    assert_eq!(store.get_range(&key, 8, u64::MAX).await.unwrap(), &MP4[8..]);
    assert_eq!(
        store.get_range(&key, 16, 16).await,
        Err(RangeError::Unsatisfiable)
    );
    assert!(store.get_range(&key, 8, 7).await.is_err());
}

#[tokio::test]
async fn local_stream_and_range() {
    split_signature_and_inclusive_range(Backend::local(1024)).await;
}

#[tokio::test]
async fn s3_stream_and_range() {
    split_signature_and_inclusive_range(Backend::s3(1024)).await;
}

const WEBM: &[u8] = b"\x1a\x45\xdf\xa3\x87\x42\x82\x84webm\x18\x53\x80\x67\xff\x16\x54\xae\x6b\x85\xae\x83\x83\x81\x02";
const PART: usize = 8 * 1024 * 1024;

async fn assert_empty(backend: &Backend) {
    assert!(backend.stored().await.is_empty());
    if let Backend::S3 { prefix, .. } = backend {
        assert!(!prefix.has_open_uploads().await);
    }
}

async fn rejects_partial_uploads(backend: Backend) {
    let store = backend.store();
    let key = backend.unique_key();
    let bad = stream::iter([Ok(b"not a recording".to_vec())]);
    assert_eq!(
        store
            .put_stream(&key, ContentKind::Mp4, PART as u64, Box::pin(bad))
            .await,
        Err(StorageError::UnsupportedContent)
    );
    assert_empty(&backend).await;
    let mismatch = stream::iter([Ok(WEBM.to_vec())]);
    assert_eq!(
        store
            .put_stream(&key, ContentKind::Mp4, PART as u64, Box::pin(mismatch))
            .await,
        Err(StorageError::ContentMismatch {
            declared: ContentKind::Mp4,
            detected: ContentKind::Webm
        })
    );
    assert_empty(&backend).await;
    let limit = PART as u64;
    for tail in [Ok(vec![0]), Err(StorageError::Empty)] {
        let expected = tail
            .as_ref()
            .err()
            .copied()
            .unwrap_or(StorageError::TooLarge { limit });
        let chunks = stream::iter([Ok(MP4.to_vec()), Ok(vec![0; PART - MP4.len()]), tail]);
        assert_eq!(
            store
                .put_stream(&key, ContentKind::Mp4, limit, Box::pin(chunks))
                .await,
            Err(expected)
        );
        assert_empty(&backend).await;
    }
    // Stop the producer after one full part has reached the backend.
    let (sent, received) = tokio::sync::oneshot::channel();
    let chunks = stream::iter([Ok(MP4.to_vec()), Ok(vec![0; PART - MP4.len()])]).chain(
        stream::once(async move {
            sent.send(()).unwrap();
            std::future::pending().await
        }),
    );
    let mut upload = store.put_stream(&key, ContentKind::Mp4, limit, Box::pin(chunks));
    tokio::select! {
        result = &mut upload => panic!("unexpected completion {result:?}"),
        ready = received => ready.unwrap(),
    }
    if let Backend::S3 { prefix, .. } = &backend {
        assert!(prefix.has_open_uploads().await);
    }
    drop(upload);
    if let Backend::S3 { prefix, .. } = &backend {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while prefix.has_open_uploads().await {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("abort the dropped upload");
    }
    assert_empty(&backend).await;
}

#[tokio::test]
async fn local_rejects_partial_uploads() {
    rejects_partial_uploads(Backend::local(1024)).await;
}

#[tokio::test]
async fn s3_rejects_partial_uploads() {
    rejects_partial_uploads(Backend::s3(1024)).await;
}

async fn large_webm(backend: Backend) {
    let key = backend.unique_key();
    let store = backend.store();
    let block = 64 * 1024;
    let count = 3 * PART / block;
    let chunks = stream::iter((0..count).map(move |index| Ok(vec![index as u8; block])));
    let input = stream::iter([Ok(WEBM.to_vec())]).chain(chunks);
    let size = (count * block + WEBM.len()) as u64;
    let stored = store
        .put_stream(&key, ContentKind::Webm, size, Box::pin(input))
        .await
        .unwrap();
    let mut digest = Sha256::new();
    digest.update(WEBM);
    for index in 0..count {
        digest.update(vec![index as u8; block]);
    }
    assert_eq!(stored.sha256, hex::encode(digest.finalize()));
    assert_eq!(stored.size_bytes, size);
    let first = store.get_range(&key, 0, u64::MAX).await.unwrap();
    assert_eq!(first.len(), PART);
    assert!(webm_tracks(&first).unwrap().audio_only());
    assert_eq!(
        store
            .get_range(&key, PART as u64 - 1, PART as u64)
            .await
            .unwrap(),
        [127, 127]
    );
    assert_eq!(
        store.get_range(&key, size - 1, u64::MAX).await.unwrap(),
        [127]
    );
    assert_eq!(
        store.get_range(&key, u64::MAX, u64::MAX).await,
        Err(RangeError::Unsatisfiable)
    );
}

#[tokio::test]
async fn local_large_webm() {
    large_webm(Backend::local(1024)).await;
}

#[tokio::test]
async fn s3_large_webm() {
    large_webm(Backend::s3(1024)).await;
}

#[test]
fn webm_track_types_and_bounds() {
    assert_eq!(ContentKind::detect(WEBM), Some(ContentKind::Webm));
    assert_eq!(
        ContentKind::from_media_type("audio/webm"),
        Some(ContentKind::Webm)
    );
    assert!(webm_tracks(WEBM).unwrap().audio_only());
    let mut nested = WEBM.to_vec();
    nested[21] = 0x8a;
    nested[23] = 0x88;
    nested.extend_from_slice(b"\x18\x53\x80\x67\xff");
    assert!(webm_tracks(&nested).is_err());
    *nested.last_mut().unwrap() = 0x80;
    assert!(webm_tracks(&nested).is_err());
    let mut mixed = WEBM.to_vec();
    mixed[21] = 0x8a;
    mixed.extend_from_slice(b"\xae\x83\x83\x81\x01");
    assert_eq!(
        webm_tracks(&mixed).unwrap(),
        WebmTracks {
            audio: true,
            video: true,
            other: false
        }
    );
    *mixed.last_mut().unwrap() = 17;
    assert!(webm_tracks(&mixed).unwrap().other);
    assert!(!webm_tracks(&mixed).unwrap().audio_only());
    for end in 0..WEBM.len() {
        assert!(webm_tracks(&WEBM[..end]).is_err());
    }
    let mut bad = WEBM.to_vec();
    bad[8..12].copy_from_slice(b"mkv!");
    assert_eq!(ContentKind::detect(&bad), None);
    assert!(webm_tracks(&bad).is_err());
    for size in [&[0][..], &[0xff], &[1, 254, 255, 255, 255, 255, 255, 255]] {
        let mut bad = WEBM[..21].to_vec();
        bad.extend_from_slice(size);
        bad.extend_from_slice(&WEBM[22..]);
        assert!(webm_tracks(&bad).is_err());
    }
    let mut too_many = WEBM[..17].to_vec();
    for _ in 0..64 {
        too_many.extend_from_slice(&[0xec, 0x80]);
    }
    too_many.extend_from_slice(&WEBM[17..]);
    assert!(webm_tracks(&too_many).is_err());
    let mut late = WEBM[..17].to_vec();
    late.extend_from_slice(&[0xec, 0x10, 0x10, 0, 0]);
    late.resize(late.len() + 1024 * 1024, 0);
    late.extend_from_slice(&WEBM[17..]);
    assert!(webm_tracks(&late).is_err());
}

proptest::proptest! {
    #[test]
    fn webm_never_accepts_a_truncated_track(kind in 1u8..=255, end in 0usize..WEBM.len()) {
        let mut bytes = WEBM.to_vec();
        *bytes.last_mut().unwrap() = kind;
        proptest::prop_assert!(webm_tracks(&bytes[..end]).is_err());
        proptest::prop_assert_eq!(webm_tracks(&bytes).unwrap().audio_only(),kind == 2);
    }
}

#[tokio::test]
async fn a_text_import_with_ftyp_at_offset_four_is_still_json() {
    let json = br#"[{"xftyp":"Ada","email":"ada@example.test"}]"#;
    for backend in [Backend::local(1024), Backend::s3(1024)] {
        let key = ObjectKey::for_organization(uuid::Uuid::new_v4(), "imports", "candidates.json")
            .unwrap();
        let store = backend.store();
        if let Backend::Local { store, .. } = &backend {
            let path = store.path_of(&key);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, json).unwrap();
            assert_eq!(
                store.get(&key).await.unwrap().object.content_kind,
                ContentKind::Json
            );
            store.delete_permanently(&key).await.unwrap();
        }
        store.put(&key, json, ContentKind::Json).await.unwrap();
        let read = store.get(&key).await.unwrap();
        assert_eq!(read.object.content_kind, ContentKind::Json);
        assert_eq!(read.bytes, json);
        store.delete_permanently(&key).await.unwrap();
    }
}

#[tokio::test]
async fn local_deletion_recovers_a_partial_file_and_a_published_hard_link() {
    let backend = Backend::local(1024);
    let Backend::Local { store, .. } = &backend else {
        unreachable!()
    };
    let key = backend.unique_key();
    let path = store.path_of(&key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let temporary = path.with_file_name(format!(
        ".recording+{}.tmp",
        sha256_hex(key.as_str().as_bytes())
    ));
    for published in [false, true] {
        std::fs::write(&temporary, MP4).unwrap();
        if published {
            std::fs::hard_link(&temporary, &path).unwrap();
        }
        store.delete_permanently(&key).await.unwrap();
        assert!(backend.stored().await.is_empty());
    }
}

#[tokio::test]
async fn local_streaming_writers_and_recovery_exclude_one_another() {
    use std::sync::Arc;
    use tokio::sync::Notify;
    let backend = Backend::local(1024);
    let Backend::Local { store, dir, .. } = &backend else {
        unreachable!()
    };
    let second = ats_core::storage::LocalFsObjectStore::new(
        dir.path().to_owned(),
        vec![1; 32].into(),
        1024,
        Arc::new(ats_core::ai::SystemClock),
    );
    let key = backend.unique_key();
    let started = Notify::new();
    let resume = Notify::new();
    let chunks = stream::iter([Ok(MP4.to_vec()), Ok(vec![0; 4096])]).chain(stream::once(async {
        started.notify_one();
        resume.notified().await;
        Ok(vec![42])
    }));
    let first = store.put_stream(&key, ContentKind::Mp4, 8192, Box::pin(chunks));
    let race = async {
        started.notified().await;
        assert!(matches!(
            second.delete_permanently(&key).await,
            Err(StorageError::Backend(
                ats_core::storage::BackendFailure::Io(std::io::ErrorKind::WouldBlock)
            ))
        ));
        let other = stream::iter([Ok(MP4.to_vec())]);
        assert_eq!(
            second
                .put_stream(&key, ContentKind::Mp4, 8192, Box::pin(other))
                .await,
            Err(StorageError::AlreadyExists)
        );
        resume.notify_one();
    };
    let (stored, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(first, race)
    })
    .await
    .unwrap();
    assert_eq!(stored.unwrap().size_bytes, 4113);
    let replacement = stream::iter([Ok(MP4.to_vec())]);
    assert_eq!(
        second
            .put_stream(&key, ContentKind::Mp4, 8192, Box::pin(replacement))
            .await,
        Err(StorageError::AlreadyExists)
    );
    assert_eq!(store.get_range(&key, 4112, 4112).await.unwrap(), [42]);
    second.delete_permanently(&key).await.unwrap();
    assert!(backend.stored().await.is_empty());
}

#[tokio::test]
async fn multipart_abort_retries_after_a_transient_failure_on_error_and_drop() {
    use axum::http::{Method, StatusCode};
    use axum::response::IntoResponse;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::sync::Notify;
    for (cancel, failures) in [(false, 1), (true, 1), (false, 3), (true, 3)] {
        let attempts = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(Notify::new());
        let server = axum::Router::new().fallback({
            let attempts = attempts.clone();
            let done = done.clone();
            move |method: Method| {
                let attempts = attempts.clone();
                let done = done.clone();
                async move {
                    match method {
                        Method::POST => "<InitiateMultipartUploadResult><UploadId>test</UploadId></InitiateMultipartUploadResult>".into_response(),
                        Method::PUT => ([("etag", "part")], "").into_response(),
                        Method::DELETE if attempts.fetch_add(1, Ordering::SeqCst) < failures => {
                            if attempts.load(Ordering::SeqCst) == 3 {
                                done.notify_one();
                            }
                            StatusCode::SERVICE_UNAVAILABLE.into_response()
                        }
                        Method::DELETE => {
                            done.notify_one();
                            StatusCode::NO_CONTENT.into_response()
                        }
                        _ => StatusCode::BAD_REQUEST.into_response(),
                    }
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut settings = ats_core::testing::s3::settings_from_env();
        settings.endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let store = ats_core::storage::S3ObjectStore::new(
            settings,
            PART as u64,
            Arc::new(ats_core::ai::SystemClock),
        )
        .unwrap();
        let key = ObjectKey::for_organization(uuid::Uuid::new_v4(), "recordings", "test").unwrap();
        let started = Notify::new();
        let chunks = stream::iter([Ok(MP4.to_vec()), Ok(vec![0; PART - MP4.len()])]).chain(
            stream::once(async {
                if cancel {
                    started.notify_one();
                    std::future::pending::<()>().await;
                }
                Ok(vec![0])
            }),
        );
        let upload = store.put_stream(&key, ContentKind::Mp4, PART as u64, Box::pin(chunks));
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::select! {
                _ = started.notified() => assert!(cancel),
                error = upload => {
                    if failures == 3 {
                        assert_eq!(error, Err(StorageError::Backend(ats_core::storage::BackendFailure::Status(503))));
                    } else {
                        assert_eq!(error, Err(StorageError::TooLarge { limit: PART as u64 }));
                    }
                },
            }
            done.notified().await;
        }).await;
        server.abort();
        result.expect("abort finished after the transient error");
        assert_eq!(attempts.load(Ordering::SeqCst), (failures + 1).min(3));
    }
}

async fn checked(
    chunks: Vec<Result<Vec<u8>, StorageError>>,
    declared_audio: bool,
    limit: u64,
) -> Result<(&'static str, Vec<u8>), WebmUploadError> {
    let upload = check_webm_upload(Box::pin(stream::iter(chunks)), declared_audio, limit).await?;
    let bytes: Vec<_> = upload.stream.map(Result::unwrap).concat().await;
    Ok((upload.media_type, bytes))
}

#[tokio::test]
async fn a_webm_upload_keeps_every_byte_and_names_its_tracks() {
    let mut recording = WEBM.to_vec();
    recording.resize(2 * 1024 * 1024 + 7, 0);
    // One chunk crosses the inspected first MiB.
    let chunks = recording.chunks(700_000).map(|c| Ok(c.to_vec())).collect();
    let (media_type, bytes) = checked(chunks, true, PART as u64).await.unwrap();
    assert_eq!(media_type, "audio/webm");
    assert_eq!(bytes, recording);
    let mut video = WEBM.to_vec();
    *video.last_mut().unwrap() = 1;
    let (media_type, _) = checked(vec![Ok(video.clone())], false, 1024).await.unwrap();
    assert_eq!(media_type, "video/webm");
    assert_eq!(
        checked(vec![Ok(video)], true, 1024).await,
        Err(WebmUploadError::NotAudio)
    );
}

#[tokio::test]
async fn a_webm_upload_is_refused_before_it_is_stored() {
    let one = |bytes: &[u8]| vec![Ok(bytes.to_vec())];
    assert_eq!(
        checked(one(WEBM), false, 8).await,
        Err(WebmUploadError::TooLarge)
    );
    assert_eq!(
        checked(one(MP4), false, 1024).await,
        Err(WebmUploadError::NotWebm)
    );
    assert_eq!(
        checked(one(&WEBM[..WEBM.len() - 2]), false, 1024).await,
        Err(WebmUploadError::Unreadable)
    );
    let broken = StorageError::UnsupportedContent;
    assert_eq!(
        checked(vec![Err(broken)], false, 1024).await,
        Err(WebmUploadError::Read)
    );
}
