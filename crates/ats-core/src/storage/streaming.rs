//! Recording uploads share one size counter, signature check and digest.

use std::pin::Pin;

use futures_util::{Stream, StreamExt};
use sha2::{Digest, Sha256};

use super::{ContentKind, ObjectKey, StorageError, StoredObject};

pub type ObjectStream<'a> = Pin<Box<dyn Stream<Item = Result<Vec<u8>, StorageError>> + Send + 'a>>;
pub const MAX_RANGE_BYTES: u64 = 8 * 1024 * 1024;
const SIGNATURE_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RangeError {
    #[error("the byte range is unsatisfiable")]
    Unsatisfiable,
    #[error(transparent)]
    Storage(#[from] StorageError),
}

pub(super) fn range_end(first: u64, last: u64) -> Result<u64, RangeError> {
    if last < first {
        return Err(RangeError::Unsatisfiable);
    }
    Ok(last.min(first.saturating_add(MAX_RANGE_BYTES - 1)))
}

pub(super) struct Recording<'a> {
    stream: ObjectStream<'a>,
    limit: u64,
    digest: Sha256,
    size: u64,
    kind: ContentKind,
}

impl<'a> Recording<'a> {
    /// Keep the chunks that cover the signature so the first write can replay
    /// them without copying the tail of a large input chunk.
    pub async fn start(
        stream: ObjectStream<'a>,
        kind: ContentKind,
        limit: u64,
    ) -> Result<(Self, Vec<Vec<u8>>), StorageError> {
        if !matches!(kind, ContentKind::Mp4 | ContentKind::Webm) {
            return Err(StorageError::UnsupportedContent);
        }
        let mut upload = Self {
            stream,
            limit,
            digest: Sha256::new(),
            size: 0,
            kind,
        };
        let mut prefix = Vec::with_capacity(SIGNATURE_BYTES);
        let mut initial = Vec::new();
        while prefix.len() < SIGNATURE_BYTES {
            let Some(chunk) = upload.next().await? else {
                break;
            };
            if chunk.is_empty() {
                continue;
            }
            prefix.extend_from_slice(&chunk[..chunk.len().min(SIGNATURE_BYTES - prefix.len())]);
            initial.push(chunk);
        }
        if prefix.is_empty() {
            return Err(StorageError::Empty);
        }
        let detected = ContentKind::detect(&prefix).ok_or(StorageError::UnsupportedContent)?;
        if detected != kind {
            return Err(StorageError::ContentMismatch {
                declared: kind,
                detected,
            });
        }
        Ok((upload, initial))
    }

    pub async fn next(&mut self) -> Result<Option<Vec<u8>>, StorageError> {
        let Some(chunk) = self.stream.next().await.transpose()? else {
            return Ok(None);
        };
        self.size = self
            .size
            .checked_add(chunk.len() as u64)
            .filter(|size| *size <= self.limit)
            .ok_or(StorageError::TooLarge { limit: self.limit })?;
        self.digest.update(&chunk);
        Ok(Some(chunk))
    }

    pub fn finish(self, key: &ObjectKey) -> StoredObject {
        StoredObject {
            key: key.clone(),
            content_kind: self.kind,
            size_bytes: self.size,
            sha256: hex::encode(self.digest.finalize()),
        }
    }
}
