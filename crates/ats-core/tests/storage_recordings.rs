//! Interview recording storage on both backends (ADR 0026 A2).

mod storage_support;

use ats_core::storage::ContentKind;
use futures_util::stream;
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
    assert!(store.get_range(&key, 16, 16).await.is_err());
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
