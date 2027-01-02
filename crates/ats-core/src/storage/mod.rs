//! Object storage (spec §5.5).
//!
//! Files live behind the [`ObjectStore`] trait, with two implementations: [`S3ObjectStore`]
//! (AWS S3, Cloudflare R2, MinIO, SeaweedFS) and [`LocalFsObjectStore`] (a directory, also the
//! fake for tests). Every rule that protects the system lives here, not in the callers:
//!
//! - **Tenant isolation.** An [`ObjectKey`] is built only through
//!   [`ObjectKey::for_organization`], so every object belongs to one organization by
//!   construction, and no raw user file name ever becomes a key.
//! - **Validation before write.** `put` checks the size and the [magic bytes](ContentKind::detect)
//!   before anything is written. A rejected file leaves nothing behind.
//! - **Immutability.** `put` never overwrites: an existing key is [`StorageError::AlreadyExists`].
//! - **Signed URLs.** Read access to one object until `expires_at`, served as an attachment with
//!   the canonical media type. A signed URL is never logged in full.
//! - **Hard delete.** [`ObjectStore::delete_permanently`] removes every copy of the bytes,
//!   including every version on a versioned bucket.
//!
//! Errors are fixed text: no error, log line, or `Debug` output contains file contents, a
//! credential, an endpoint, a bucket name, a path, or a signed URL (REL-08). Logs carry object
//! keys, sizes, and status codes only.

mod detect;
mod key;
mod local;
mod s3;
mod settings;
mod streaming;
mod webm;

pub use streaming::{MAX_RANGE_BYTES, ObjectStream, RangeError};
pub use webm::{
    CheckedWebm, UnreadableWebm, WebmTracks, WebmUploadError, check_webm_upload, webm_tracks,
};

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;

pub use key::{KeyError, ObjectKey};
pub use local::LocalFsObjectStore;
pub use s3::{S3ObjectStore, S3Settings};
pub use settings::{StorageBackend, StorageSettings};

#[cfg(feature = "test-support")]
pub(crate) use s3::S3Client;

/// A boxed, sendable future, so [`ObjectStore`] can be used as `dyn ObjectStore`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The default `STORAGE_MAX_OBJECT_BYTES`: 25 MiB.
pub const DEFAULT_MAX_OBJECT_BYTES: u64 = 25 * 1024 * 1024;
/// The shortest signed URL lifetime.
pub const MIN_SIGNED_URL_TTL: Duration = Duration::from_secs(1);
/// The longest signed URL lifetime.
pub const MAX_SIGNED_URL_TTL: Duration = Duration::from_secs(60 * 60);
/// The `Content-Disposition` every signed download is served with.
pub const ATTACHMENT: &str = "attachment";

/// The kinds of file the store accepts. Each has one canonical media type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContentKind {
    Pdf,
    Docx,
    Png,
    Jpeg,
    Ogg,
    Mp4,
    Webm,
    /// The importer's files. Text has no signature, so these two are not in [`Self::ALL`]: a
    /// write only checks that the bytes are text without a `NUL` (ADR 0024 A4). The importer's
    /// parser is the real check, and no route serves such a file back.
    Csv,
    Json,
}

impl ContentKind {
    /// Legacy upload kinds. Recordings require the separate streaming interface.
    pub const ALL: [ContentKind; 5] = [Self::Pdf, Self::Docx, Self::Png, Self::Jpeg, Self::Ogg];

    /// The canonical media type, used as `Content-Type` on storage and on every download.
    pub fn media_type(self) -> &'static str {
        match self {
            Self::Pdf => "application/pdf",
            Self::Docx => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Ogg => "audio/ogg",
            Self::Mp4 => "video/mp4",
            Self::Webm => "video/webm",
            Self::Csv => "text/csv",
            Self::Json => "application/json",
        }
    }

    /// The kind whose canonical media type is exactly `media_type`.
    pub fn from_media_type(media_type: &str) -> Option<Self> {
        if media_type == "audio/webm" {
            return Some(Self::Webm);
        }
        Self::ALL
            .into_iter()
            .chain([Self::Csv, Self::Json, Self::Mp4, Self::Webm])
            .find(|k| k.media_type() == media_type)
    }

    /// The text kind of content that holds no `NUL` and no signature of another kind.
    fn text(bytes: &[u8]) -> Option<Self> {
        if bytes.contains(&0) || detect::detect_legacy(bytes).is_some() {
            return None;
        }
        let first = bytes
            .strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(bytes)
            .iter()
            .find(|byte| !byte.is_ascii_whitespace());
        Some(if first == Some(&b'[') {
            Self::Json
        } else {
            Self::Csv
        })
    }

    /// Detects the kind from the content alone: never a file name or a client-supplied media
    /// type. `None` for anything that is not one of the supported kinds, including empty input
    /// and other ZIP formats such as XLSX or a macro-enabled `.docm`. A ZIP is classified from
    /// its central directory only, and no entry is ever decompressed.
    pub fn detect(bytes: &[u8]) -> Option<Self> {
        detect::detect(bytes)
    }

    /// A short, stable name for logs and metrics.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Docx => "docx",
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Ogg => "ogg",
            Self::Mp4 => "mp4",
            Self::Webm => "webm",
            Self::Csv => "csv",
            Self::Json => "json",
        }
    }
}

impl fmt::Display for ContentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What the store knows about one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredObject {
    pub key: ObjectKey,
    pub content_kind: ContentKind,
    pub size_bytes: u64,
    /// The SHA-256 of the content, lowercase hex.
    pub sha256: String,
}

/// Read access to one object until `expires_at`. `Debug` hides the URL: it is a bearer
/// credential and is never logged in full.
#[derive(Clone, PartialEq, Eq)]
pub struct SignedUrl {
    /// An absolute presigned URL (S3), or the API path `/v1/files/{token}` (local backend).
    pub url: String,
    pub expires_at: Timestamp,
}

impl fmt::Debug for SignedUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignedUrl")
            .field("url", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Proof that an object's bytes were erased.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErasureReceipt {
    pub key: ObjectKey,
    pub erased_at: Timestamp,
}

/// An object read back from the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectContent {
    pub object: StoredObject,
    pub bytes: Vec<u8>,
}

/// Every way a storage operation can fail. `Display` is fixed text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StorageError {
    /// The content is not one of the supported kinds.
    #[error("the file content is not a supported type")]
    UnsupportedContent,
    /// The content is a supported kind, but not the one the caller declared.
    #[error("the file content does not match the declared type")]
    ContentMismatch {
        declared: ContentKind,
        detected: ContentKind,
    },
    /// The content is empty.
    #[error("the file is empty")]
    Empty,
    /// The content is larger than `limit` bytes.
    #[error("the file is larger than the limit")]
    TooLarge { limit: u64 },
    /// An object already exists under the key. Objects are immutable.
    #[error("an object already exists under this key")]
    AlreadyExists,
    /// No object exists under the key (or a download token is not valid).
    #[error("the object does not exist")]
    NotFound,
    /// The signed URL lifetime is outside 1 s to 1 h.
    #[error("the signed URL lifetime is out of range")]
    InvalidTtl,
    /// The storage backend failed or is unreachable.
    #[error("the storage backend failed")]
    Backend(BackendFailure),
}

impl StorageError {
    /// A short, stable name for logs and metrics.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::UnsupportedContent => "unsupported_content",
            Self::ContentMismatch { .. } => "content_mismatch",
            Self::Empty => "empty",
            Self::TooLarge { .. } => "too_large",
            Self::AlreadyExists => "already_exists",
            Self::NotFound => "not_found",
            Self::InvalidTtl => "invalid_ttl",
            Self::Backend(_) => "backend",
        }
    }
}

/// Why the backend failed, without any text from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendFailure {
    /// The backend could not be reached, or the request timed out.
    Unreachable,
    /// The backend answered with an unexpected HTTP status.
    Status(u16),
    /// A filesystem operation failed.
    Io(std::io::ErrorKind),
    /// The backend answered with something the store cannot interpret, or a stored object is
    /// not one the store wrote.
    InvalidResponse,
    /// The store could not be built from its settings.
    Configuration,
}

impl fmt::Display for BackendFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable => f.write_str("unreachable"),
            Self::Status(status) => write!(f, "unexpected status {status}"),
            Self::Io(kind) => write!(f, "io error: {kind}"),
            Self::InvalidResponse => f.write_str("invalid response"),
            Self::Configuration => f.write_str("invalid configuration"),
        }
    }
}

/// A file store. Implementations validate every `put` with [`validate`] before writing.
pub trait ObjectStore: Send + Sync + fmt::Debug {
    /// Stores `bytes` under `key` if they are a valid file of the `declared` kind and no object
    /// exists under `key` yet. A rejected file leaves nothing behind.
    fn put<'a>(
        &'a self,
        key: &'a ObjectKey,
        bytes: &'a [u8],
        declared: ContentKind,
    ) -> BoxFuture<'a, Result<StoredObject, StorageError>>;

    /// Store an MP4 or WebM recording at a fresh key. The recording limit is
    /// independent of the ordinary file limit. Persist the returned hash with the row.
    fn put_stream<'a>(
        &'a self,
        key: &'a ObjectKey,
        kind: ContentKind,
        limit: u64,
        stream: ObjectStream<'a>,
    ) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        let _ = (key, kind, limit, stream);
        Box::pin(async { Err(StorageError::Backend(BackendFailure::Configuration)) })
    }

    /// Read inclusive byte offsets, clipped to EOF and at most 8 MiB.
    fn get_range<'a>(
        &'a self,
        key: &'a ObjectKey,
        first: u64,
        last: u64,
    ) -> BoxFuture<'a, Result<Vec<u8>, RangeError>> {
        let _ = (key, first, last);
        Box::pin(async { Err(StorageError::Backend(BackendFailure::Configuration).into()) })
    }

    fn get<'a>(&'a self, key: &'a ObjectKey) -> BoxFuture<'a, Result<ObjectContent, StorageError>>;
    /// A bounded read for callers with a tighter budget than the store's object limit.
    fn get_bounded<'a>(
        &'a self,
        key: &'a ObjectKey,
        limit: u64,
    ) -> BoxFuture<'a, Result<ObjectContent, StorageError>> {
        Box::pin(async move {
            let content = self.get(key).await?;
            if content.bytes.len() as u64 > limit {
                return Err(StorageError::TooLarge { limit });
            }
            Ok(content)
        })
    }

    fn head<'a>(&'a self, key: &'a ObjectKey) -> BoxFuture<'a, Result<StoredObject, StorageError>>;

    /// A URL that reads the object until `now + ttl`. `ttl` is 1 s to 1 h.
    fn signed_download_url<'a>(
        &'a self,
        key: &'a ObjectKey,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<SignedUrl, StorageError>>;

    /// Erases every copy of the object's bytes. Idempotent: erasing a missing key succeeds.
    fn delete_permanently<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> BoxFuture<'a, Result<ErasureReceipt, StorageError>>;

    /// Succeeds when the bucket or root directory is reachable.
    fn check_ready(&self) -> BoxFuture<'_, Result<(), StorageError>>;
}

/// Validates content before it is written: not empty, at most `limit` bytes, a supported kind,
/// and the kind the caller declared.
pub fn validate(bytes: &[u8], declared: ContentKind, limit: u64) -> Result<(), StorageError> {
    if bytes.is_empty() {
        return Err(StorageError::Empty);
    }
    if bytes.len() as u64 > limit {
        return Err(StorageError::TooLarge { limit });
    }
    let detected = match declared {
        // Which of the two it is stays the caller's word: the parser decides.
        ContentKind::Csv | ContentKind::Json => ContentKind::text(bytes).map(|_| declared),
        ContentKind::Mp4 | ContentKind::Webm => None,
        _ => ContentKind::detect(bytes),
    }
    .ok_or(StorageError::UnsupportedContent)?;
    if detected != declared {
        return Err(StorageError::ContentMismatch { declared, detected });
    }
    Ok(())
}

/// Checks a signed URL lifetime.
pub(crate) fn check_ttl(ttl: Duration) -> Result<(), StorageError> {
    if (MIN_SIGNED_URL_TTL..=MAX_SIGNED_URL_TTL).contains(&ttl) {
        Ok(())
    } else {
        Err(StorageError::InvalidTtl)
    }
}

/// The SHA-256 of `bytes`, lowercase hex.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

/// The configured store. The local backend is kept as its concrete type too, because the API
/// serves its download tokens.
#[derive(Debug, Clone)]
pub enum ConfiguredStore {
    S3(Arc<S3ObjectStore>),
    Local(Arc<LocalFsObjectStore>),
}

impl ConfiguredStore {
    pub fn store(&self) -> Arc<dyn ObjectStore> {
        match self {
            Self::S3(store) => store.clone(),
            Self::Local(store) => store.clone(),
        }
    }

    /// The local store, when that is the configured backend.
    pub fn local(&self) -> Option<&LocalFsObjectStore> {
        match self {
            Self::S3(_) => None,
            Self::Local(store) => Some(store),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_import_file_is_text_without_a_nul_or_a_signature() {
        for kind in [ContentKind::Csv, ContentKind::Json] {
            assert_eq!(validate(b"a;b\r\n\xe9;2", kind, 64), Ok(()));
            for refused in [&b"a\0b"[..], b"%PDF-1.7"] {
                assert_eq!(
                    validate(refused, kind, 64),
                    Err(StorageError::UnsupportedContent)
                );
            }
            assert_eq!(ContentKind::from_media_type(kind.media_type()), Some(kind));
        }
    }

    #[test]
    fn media_types_round_trip() {
        for kind in ContentKind::ALL {
            assert_eq!(ContentKind::from_media_type(kind.media_type()), Some(kind));
        }
        assert_eq!(ContentKind::from_media_type("application/zip"), None);
    }

    #[test]
    fn ttl_bounds_are_inclusive() {
        assert_eq!(check_ttl(Duration::ZERO), Err(StorageError::InvalidTtl));
        assert_eq!(
            check_ttl(Duration::from_millis(999)),
            Err(StorageError::InvalidTtl)
        );
        assert_eq!(check_ttl(MIN_SIGNED_URL_TTL), Ok(()));
        assert_eq!(check_ttl(MAX_SIGNED_URL_TTL), Ok(()));
        assert_eq!(
            check_ttl(MAX_SIGNED_URL_TTL + Duration::from_secs(1)),
            Err(StorageError::InvalidTtl)
        );
    }

    #[test]
    fn signed_url_debug_hides_the_url() {
        let url = SignedUrl {
            url: "https://bucket.example/key?X-Amz-Signature=secret".to_owned(),
            expires_at: Timestamp::UNIX_EPOCH,
        };
        let debug = format!("{url:?}");
        assert!(!debug.contains("secret"), "{debug}");
        assert!(!debug.contains("bucket.example"), "{debug}");
    }

    #[test]
    fn validation_order_is_empty_then_size_then_kind() {
        assert_eq!(
            validate(b"", ContentKind::Pdf, 10),
            Err(StorageError::Empty)
        );
        assert_eq!(
            validate(b"%PDF-1.7 and more", ContentKind::Pdf, 5),
            Err(StorageError::TooLarge { limit: 5 })
        );
        assert_eq!(
            validate(b"hello", ContentKind::Pdf, 10),
            Err(StorageError::UnsupportedContent)
        );
        assert_eq!(
            validate(b"%PDF-1.7", ContentKind::Png, 10),
            Err(StorageError::ContentMismatch {
                declared: ContentKind::Png,
                detected: ContentKind::Pdf,
            })
        );
        assert_eq!(validate(b"%PDF-1.7", ContentKind::Pdf, 10), Ok(()));
    }
}
