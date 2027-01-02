#![cfg(feature = "enterprise")]

use ats_core::ai::SystemClock;
use ats_core::extensions::interviewer::{Error, RecordingUpload};
use ats_core::secret::Secret;
use ats_core::storage::{BackendFailure, LocalFsObjectStore, ObjectKey, ObjectStore, StorageError};
use ats_ee::interviewer::attempt_recording;
use futures_util::stream;
use std::sync::Arc;
use uuid::Uuid;

/// A WebM header and one audio track; the last byte is the track type.
const AUDIO: &[u8] = b"\x1a\x45\xdf\xa3\x87\x42\x82\x84webm\x18\x53\x80\x67\xff\x16\x54\xae\x6b\x85\xae\x83\x83\x81\x02";

fn video() -> Vec<u8> {
    let mut bytes = AUDIO.to_vec();
    *bytes.last_mut().expect("a track type") = 1;
    bytes
}

struct Store {
    _dir: tempfile::TempDir,
    store: LocalFsObjectStore,
    key: ObjectKey,
}

impl Store {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = LocalFsObjectStore::new(
            dir.path().to_path_buf(),
            Secret::new(vec![7; 32]),
            1024,
            Arc::new(SystemClock),
        );
        let key =
            ObjectKey::for_organization(Uuid::new_v4(), "interviews", "recording").expect("a key");
        Self {
            _dir: dir,
            store,
            key,
        }
    }

    async fn upload(
        &self,
        content_type: &str,
        limit: u64,
        chunks: Vec<Result<Vec<u8>, StorageError>>,
    ) -> Result<(&'static str, i64), Error> {
        let upload = RecordingUpload {
            content_type: content_type.to_owned(),
            limit,
            body: Box::pin(stream::iter(chunks)),
        };
        attempt_recording::store(&self.store, &self.key, upload)
            .await
            .map(|file| (file.media_type, file.size_bytes))
    }

    async fn is_empty(&self) -> bool {
        matches!(self.store.get(&self.key).await, Err(StorageError::NotFound))
    }
}

#[tokio::test]
async fn an_audio_webm_recording_is_stored_under_its_key() {
    for content_type in ["audio/webm", "audio/webm;codecs=opus"] {
        let store = Store::new();
        let chunks = AUDIO.chunks(5).map(|chunk| Ok(chunk.to_vec())).collect();
        let stored = store.upload(content_type, 1024, chunks).await;
        assert_eq!(
            stored.map_err(|error| format!("{error:?}")),
            Ok(("audio/webm", AUDIO.len() as i64))
        );
        let object = store.store.get(&store.key).await.expect("the object");
        assert_eq!(object.bytes, AUDIO);
    }
}

#[tokio::test]
async fn a_refused_recording_leaves_no_object() {
    let broken = || StorageError::Backend(BackendFailure::Io(std::io::ErrorKind::UnexpectedEof));
    let mut late_break = AUDIO.to_vec();
    late_break.resize(2 * 1024 * 1024, 0);
    for (content_type, limit, chunks, expected) in [
        (
            "video/webm",
            1024,
            vec![Ok(AUDIO.to_vec())],
            "UnsupportedMedia",
        ),
        (
            "audio/mp4",
            1024,
            vec![Ok(AUDIO.to_vec())],
            "UnsupportedMedia",
        ),
        (
            "audio/webm",
            1024,
            vec![Ok(b"not a recording".to_vec())],
            "UnsupportedMedia",
        ),
        ("audio/webm", 1024, vec![], "UnsupportedMedia"),
        (
            "audio/webm",
            1024,
            vec![Ok(video())],
            "InvalidMedia(\"media.video_not_allowed\")",
        ),
        (
            "audio/webm",
            1024,
            vec![Ok(AUDIO[..AUDIO.len() - 2].to_vec())],
            "InvalidMedia(\"media.unreadable\")",
        ),
        ("audio/webm", 8, vec![Ok(AUDIO.to_vec())], "TooLarge"),
        // Over the limit only after the inspected first MiB.
        (
            "audio/webm",
            1024 * 1024 + 1,
            vec![Ok(late_break.clone())],
            "TooLarge",
        ),
        ("audio/webm", 1024, vec![Err(broken())], "Unavailable"),
        (
            "audio/webm",
            4 * 1024 * 1024,
            vec![Ok(late_break), Err(broken())],
            "Unavailable",
        ),
    ] {
        let store = Store::new();
        let error = store
            .upload(content_type, limit, chunks)
            .await
            .expect_err(expected);
        assert_eq!(format!("{error:?}"), expected);
        assert!(store.is_empty().await, "{expected}");
    }
}
