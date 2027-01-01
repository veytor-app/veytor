//! [`LocalFsObjectStore`]: objects as files under a root directory.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use jiff::Timestamp;
use sha2::Sha256;

use super::ObjectStream;
use super::streaming::{Recording, range_end};
use super::{
    BackendFailure, BoxFuture, ContentKind, ErasureReceipt, ObjectContent, ObjectKey, ObjectStore,
    SignedUrl, StorageError, StoredObject, check_ttl, sha256_hex, validate,
};
use crate::ai::Clock;
use crate::secret::Secret;

/// The API path that serves download tokens. The token is appended.
pub const DOWNLOAD_PATH: &str = "/v1/files/";
/// The shortest `STORAGE_SIGNING_KEY`, in bytes.
pub const MIN_SIGNING_KEY_BYTES: usize = 32;
/// The longest token [`LocalFsObjectStore::open_download`] looks at. A key is at most 512 bytes,
/// so a valid token is well under this.
const MAX_TOKEN_LEN: usize = 1024;
const TOKEN_VERSION: &str = "v1";
/// Separates the signed fields, so no key and expiry pair signs the same bytes as another.
const MAC_CONTEXT: &[u8] = b"talvoro-file-download-v1\n";

/// Objects as files under a root directory (`STORAGE_LOCAL_ROOT`). Also the fake for tests,
/// on a temporary directory.
///
/// `put` writes a temporary file in the target's directory, flushes it to disk, and then
/// hard-links it to the final name, which fails if that name exists: an object is never
/// overwritten, a concurrent `put` on the same key cannot win twice, and a crash never leaves a
/// partial object under the final key. The temporary file is removed in every case.
///
/// Download tokens (`/v1/files/{token}`) carry the key and the expiry, signed with
/// HMAC-SHA256 under `STORAGE_SIGNING_KEY`.
pub struct LocalFsObjectStore {
    root: PathBuf,
    signing_key: Secret<Vec<u8>>,
    max_object_bytes: u64,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for LocalFsObjectStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalFsObjectStore")
            .field("root", &"[path]")
            .field("signing_key", &self.signing_key)
            .field("max_object_bytes", &self.max_object_bytes)
            .finish_non_exhaustive()
    }
}

impl LocalFsObjectStore {
    /// Touches nothing on disk: a missing root shows up in [`ObjectStore::check_ready`].
    pub fn new(
        root: PathBuf,
        signing_key: Secret<Vec<u8>>,
        max_object_bytes: u64,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            root,
            signing_key,
            max_object_bytes,
            clock,
        }
    }

    /// The file that holds `key`. The key grammar has no `.` or `..` segment and no leading
    /// `/`, so the path is always inside the root.
    pub fn path_of(&self, key: &ObjectKey) -> PathBuf {
        self.root.join(key.as_str())
    }

    /// Reads the object a download token grants. A malformed, tampered, or expired token and
    /// a deleted object are all [`StorageError::NotFound`], so a caller cannot tell them apart.
    pub async fn open_download(&self, token: &str) -> Result<ObjectContent, StorageError> {
        let Some(key) = self.verify_token(token) else {
            tracing::info!(outcome = "refused", "download token");
            return Err(StorageError::NotFound);
        };
        self.get(&key).await
    }

    fn mac(&self, key: &ObjectKey, expires: i64) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(self.signing_key.expose())
            .expect("HMAC accepts a key of any length");
        mac.update(MAC_CONTEXT);
        mac.update(key.as_str().as_bytes());
        mac.update(b"\n");
        mac.update(expires.to_string().as_bytes());
        mac
    }

    fn token(&self, key: &ObjectKey, expires: i64) -> String {
        let tag = self.mac(key, expires).finalize().into_bytes();
        format!(
            "{TOKEN_VERSION}.{}.{expires}.{}",
            URL_SAFE_NO_PAD.encode(key.as_str()),
            URL_SAFE_NO_PAD.encode(tag)
        )
    }

    /// The key a token grants, if its signature is valid (compared in constant time) and it
    /// has not expired on the store's clock.
    fn verify_token(&self, token: &str) -> Option<ObjectKey> {
        if token.len() > MAX_TOKEN_LEN {
            return None;
        }
        let mut parts = token.split('.');
        let (version, key, expires, tag) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        if version != TOKEN_VERSION || parts.next().is_some() {
            return None;
        }
        let key = String::from_utf8(URL_SAFE_NO_PAD.decode(key).ok()?).ok()?;
        let key = ObjectKey::parse(&key).ok()?;
        if expires.is_empty() || !expires.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let expires: i64 = expires.parse().ok()?;
        let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
        self.mac(&key, expires).verify_slice(&tag).ok()?;
        (self.clock.now().as_second() < expires).then_some(key)
    }

    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        tokio::task::spawn_blocking(work)
            .await
            .map_err(|_| StorageError::Backend(BackendFailure::Io(io::ErrorKind::Other)))?
    }
}

fn io_error(err: &io::Error) -> StorageError {
    match err.kind() {
        // A path through a file, or a directory where the object would be: no such object.
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::IsADirectory => {
            StorageError::NotFound
        }
        kind => StorageError::Backend(BackendFailure::Io(kind)),
    }
}

/// Reads a stored file and describes it.
fn read_object(path: &Path, key: ObjectKey) -> Result<ObjectContent, StorageError> {
    read_bounded(path, key, u64::MAX)
}

fn read_bounded(path: &Path, key: ObjectKey, limit: u64) -> Result<ObjectContent, StorageError> {
    let file = File::open(path).map_err(|err| io_error(&err))?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|err| io_error(&err))?;
    if bytes.len() as u64 > limit {
        return Err(StorageError::TooLarge { limit });
    }
    // Only the importer stores text, under its own namespace.
    let text = || {
        key.as_str()
            .contains("/imports/")
            .then(|| ContentKind::text(&bytes))
            .flatten()
    };
    let content_kind = text()
        .or_else(|| ContentKind::detect(&bytes))
        .ok_or(StorageError::Backend(BackendFailure::InvalidResponse))?;
    Ok(ObjectContent {
        object: StoredObject {
            key,
            content_kind,
            size_bytes: bytes.len() as u64,
            sha256: sha256_hex(&bytes),
        },
        bytes,
    })
}

/// Writes `bytes` to a new file at `path` without ever replacing an existing one.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut temp = Temporary::create(path)?;
    temp.file.write_all(bytes)?;
    temp.publish(path)
}

struct Temporary {
    path: PathBuf,
    file: File,
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_file(&self.path) {
            tracing::warn!(io_kind = %err.kind(), "cannot remove a temporary upload file");
        }
    }
}

fn recording_path(path: &Path, key: &ObjectKey) -> PathBuf {
    let digest = sha256_hex(key.as_str().as_bytes());
    path.with_file_name(format!(".recording+{digest}.tmp"))
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

impl Temporary {
    // Both writers and sweepers acquire the same lock, even when only the
    // published name exists. The kernel releases it on process exit.
    fn lock_recording(path: &Path) -> io::Result<File> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        file.try_lock().map_err(io::Error::from)?;
        // A previous holder may have unlinked and replaced the name between
        // open and lock. Never write to a detached inode or unlink its successor.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let opened = file.metadata()?;
            let current = fs::symlink_metadata(path).map_err(|err| {
                if err.kind() == io::ErrorKind::NotFound {
                    io::ErrorKind::WouldBlock.into()
                } else {
                    err
                }
            })?;
            if (opened.dev(), opened.ino()) != (current.dev(), current.ino()) {
                return Err(io::ErrorKind::WouldBlock.into());
            }
        }
        Ok(file)
    }

    fn create_recording(path: &Path, temporary: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let file = Self::lock_recording(&temporary).map_err(|err| {
            if err.kind() == io::ErrorKind::WouldBlock {
                io::ErrorKind::AlreadyExists.into()
            } else {
                err
            }
        })?;
        let upload = Self {
            path: temporary,
            file,
        };
        if path.try_exists()? {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        upload.file.set_len(0)?;
        Ok(upload)
    }

    fn create(path: &Path) -> io::Result<Self> {
        let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(directory)?;
        if fs::symlink_metadata(path).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let path = directory.join(format!(".put-{}.tmp", uuid::Uuid::new_v4().simple()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self { path, file })
    }

    fn publish(self, path: &Path) -> io::Result<()> {
        self.file.sync_all()?;
        // An ordinary rename can replace a concurrent winner. Publish atomically
        // with the same no-clobber operation as put, then unlink the temporary name.
        fs::hard_link(&self.path, path)?;
        drop(self);
        if let Some(directory) = path.parent()
            && let Ok(dir) = File::open(directory)
        {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

fn write_error(err: io::Error) -> StorageError {
    match err.kind() {
        io::ErrorKind::AlreadyExists => StorageError::AlreadyExists,
        kind => StorageError::Backend(BackendFailure::Io(kind)),
    }
}

impl ObjectStore for LocalFsObjectStore {
    fn put<'a>(
        &'a self,
        key: &'a ObjectKey,
        bytes: &'a [u8],
        declared: ContentKind,
    ) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        Box::pin(async move {
            if let Err(err) = validate(bytes, declared, self.max_object_bytes) {
                tracing::info!(key = %key, outcome = err.kind(), "object rejected");
                return Err(err);
            }
            let stored = StoredObject {
                key: key.clone(),
                content_kind: declared,
                size_bytes: bytes.len() as u64,
                sha256: sha256_hex(bytes),
            };
            let path = self.path_of(key);
            let owned = bytes.to_vec();
            self.blocking(move || write_new(&path, &owned).map_err(write_error))
                .await
                .inspect_err(
                    |err| tracing::warn!(key = %key, outcome = err.kind(), "put failed"),
                )?;
            tracing::info!(
                key = %key,
                kind = declared.as_str(),
                size_bytes = stored.size_bytes,
                "object stored"
            );
            Ok(stored)
        })
    }

    fn put_stream<'a>(
        &'a self,
        key: &'a ObjectKey,
        kind: ContentKind,
        limit: u64,
        stream: ObjectStream<'a>,
    ) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        Box::pin(async move {
            let (mut recording, initial) = Recording::start(stream, kind, limit).await?;
            let path = self.path_of(key);
            let target = path.clone();
            let staging = recording_path(&path, key);
            let mut temporary = self
                .blocking(move || {
                    let mut temp =
                        Temporary::create_recording(&target, staging).map_err(write_error)?;
                    for chunk in initial {
                        temp.file.write_all(&chunk).map_err(write_error)?;
                    }
                    Ok(temp)
                })
                .await?;
            while let Some(chunk) = recording.next().await? {
                temporary = self
                    .blocking(move || {
                        temporary.file.write_all(&chunk).map_err(write_error)?;
                        Ok(temporary)
                    })
                    .await?;
            }
            self.blocking(move || temporary.publish(&path).map_err(write_error))
                .await?;
            Ok(recording.finish(key))
        })
    }

    fn get_range<'a>(
        &'a self,
        key: &'a ObjectKey,
        first: u64,
        last: u64,
    ) -> BoxFuture<'a, Result<Vec<u8>, crate::storage::RangeError>> {
        Box::pin(async move {
            let end = range_end(first, last)?;
            let path = self.path_of(key);
            let result = self
                .blocking(move || {
                    let mut file = File::open(path).map_err(|err| io_error(&err))?;
                    let size = file.metadata().map_err(|err| io_error(&err))?.len();
                    if first >= size {
                        return Ok(None);
                    }
                    let len = (end.min(size - 1) - first + 1) as usize;
                    file.seek(SeekFrom::Start(first))
                        .map_err(|err| io_error(&err))?;
                    let mut bytes = vec![0; len];
                    file.read_exact(&mut bytes).map_err(|err| io_error(&err))?;
                    Ok(Some(bytes))
                })
                .await?;
            result.ok_or(crate::storage::RangeError::Unsatisfiable)
        })
    }

    fn get<'a>(&'a self, key: &'a ObjectKey) -> BoxFuture<'a, Result<ObjectContent, StorageError>> {
        Box::pin(async move {
            let path = self.path_of(key);
            let key = key.clone();
            self.blocking(move || read_object(&path, key)).await
        })
    }

    fn get_bounded<'a>(
        &'a self,
        key: &'a ObjectKey,
        limit: u64,
    ) -> BoxFuture<'a, Result<ObjectContent, StorageError>> {
        Box::pin(async move {
            let path = self.path_of(key);
            let key = key.clone();
            self.blocking(move || read_bounded(&path, key, limit)).await
        })
    }

    fn head<'a>(&'a self, key: &'a ObjectKey) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        Box::pin(async move { self.get(key).await.map(|content| content.object) })
    }

    fn signed_download_url<'a>(
        &'a self,
        key: &'a ObjectKey,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<SignedUrl, StorageError>> {
        Box::pin(async move {
            check_ttl(ttl)?;
            let path = self.path_of(key);
            let is_file = self
                .blocking(move || match fs::metadata(&path) {
                    Ok(metadata) => Ok(metadata.is_file()),
                    Err(err) => Err(io_error(&err)),
                })
                .await?;
            if !is_file {
                return Err(StorageError::NotFound);
            }
            let ttl_secs = i64::try_from(ttl.as_secs()).map_err(|_| StorageError::InvalidTtl)?;
            let expires = self.clock.now().as_second() + ttl_secs;
            let expires_at = Timestamp::from_second(expires)
                .map_err(|_| StorageError::Backend(BackendFailure::Configuration))?;
            Ok(SignedUrl {
                url: format!("{DOWNLOAD_PATH}{}", self.token(key, expires)),
                expires_at,
            })
        })
    }

    fn delete_permanently<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> BoxFuture<'a, Result<ErasureReceipt, StorageError>> {
        Box::pin(async move {
            let path = self.path_of(key);
            let staging = recording_path(&path, key);
            self.blocking(move || {
                let _lock = match Temporary::lock_recording(&staging) {
                    Ok(file) => file,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
                    Err(err) => return Err(write_error(err)),
                };
                remove_if_present(&path).map_err(write_error)?;
                // A successful erasure must account for both names, even if
                // they were links to the same inode when the process died.
                remove_if_present(&staging).map_err(write_error)
            })
            .await?;
            tracing::info!(key = %key, "object erased");
            Ok(ErasureReceipt {
                key: key.clone(),
                erased_at: self.clock.now(),
            })
        })
    }

    fn check_ready(&self) -> BoxFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            let root = self.root.clone();
            self.blocking(move || match fs::metadata(&root) {
                Ok(metadata) if metadata.is_dir() => Ok(()),
                Ok(_) => Err(StorageError::Backend(BackendFailure::Io(
                    io::ErrorKind::NotADirectory,
                ))),
                Err(err) => Err(StorageError::Backend(BackendFailure::Io(err.kind()))),
            })
            .await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::ManualClock;

    fn store(clock: Arc<ManualClock>) -> LocalFsObjectStore {
        LocalFsObjectStore::new(
            PathBuf::from("/nonexistent"),
            Secret::new(vec![7; 32]),
            1024,
            clock,
        )
    }

    fn key() -> ObjectKey {
        ObjectKey::for_organization(uuid::Uuid::nil(), "resumes", "a").unwrap()
    }

    #[test]
    fn a_token_verifies_until_it_expires() {
        let clock = Arc::new(ManualClock::new(Timestamp::from_second(1_000).unwrap()));
        let store = store(clock.clone());
        let token = store.token(&key(), 1_060);
        assert_eq!(store.verify_token(&token), Some(key()));
        clock.set(Timestamp::from_second(1_059).unwrap());
        assert_eq!(store.verify_token(&token), Some(key()));
        clock.set(Timestamp::from_second(1_060).unwrap());
        assert_eq!(store.verify_token(&token), None, "expired at expires_at");
    }

    #[test]
    fn tampered_or_malformed_tokens_never_verify() {
        let clock = Arc::new(ManualClock::new(Timestamp::from_second(1_000).unwrap()));
        let store = store(clock);
        let token = store.token(&key(), 2_000);
        let other_key = ObjectKey::for_organization(uuid::Uuid::nil(), "resumes", "b").unwrap();
        let parts: Vec<&str> = token.split('.').collect();
        let forged_key = format!(
            "v1.{}.{}.{}",
            URL_SAFE_NO_PAD.encode(other_key.as_str()),
            parts[2],
            parts[3]
        );
        let extended = format!("v1.{}.9999999999.{}", parts[1], parts[3]);
        let other_signer = LocalFsObjectStore::new(
            PathBuf::from("/nonexistent"),
            Secret::new(vec![8; 32]),
            1024,
            Arc::new(ManualClock::new(Timestamp::from_second(1_000).unwrap())),
        );
        for bad in [
            String::new(),
            "v1".to_owned(),
            forged_key,
            extended,
            format!("v2{}", &token[2..]),
            format!("{token}.extra"),
            format!("{token}A"),
            token.replace("v1.", "v1.."),
            other_signer.token(&key(), 2_000),
            "x".repeat(MAX_TOKEN_LEN + 1),
            format!("v1.{}.+2000.{}", parts[1], parts[3]),
        ] {
            assert_eq!(store.verify_token(&bad), None, "{bad}");
        }
        assert_eq!(store.verify_token(&token), Some(key()));
    }

    #[test]
    fn a_bounded_read_rejects_a_larger_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("note");
        let bytes = crate::ai::ogg::opus_fixture(1, &[]);
        fs::write(&path, &bytes).unwrap();
        let limit = bytes.len() as u64;
        assert_eq!(
            read_bounded(&path, key(), limit - 1),
            Err(StorageError::TooLarge { limit: limit - 1 })
        );
        assert_eq!(read_bounded(&path, key(), limit).unwrap().bytes, bytes);
    }

    #[test]
    fn debug_hides_the_root_and_the_signing_key() {
        let clock = Arc::new(ManualClock::new(Timestamp::UNIX_EPOCH));
        let debug = format!("{:?}", store(clock));
        assert!(!debug.contains("nonexistent"), "{debug}");
        assert!(debug.contains("REDACTED"), "{debug}");
    }
}
