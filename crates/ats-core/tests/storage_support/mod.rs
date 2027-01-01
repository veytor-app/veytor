//! The object store contract (spec §5.5, §6 S3), run against both backends.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{Clock, SystemClock};
use ats_core::secret::Secret;
use ats_core::storage::{
    ContentKind, LocalFsObjectStore, ObjectKey, ObjectStore, S3ObjectStore, StorageError,
};
use ats_core::testing::s3::S3TestPrefix;
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const PDF: &[u8] = include_bytes!("../fixtures/storage/sample.pdf");
pub const DOCX: &[u8] = include_bytes!("../fixtures/storage/sample.docx");
pub const PNG: &[u8] = include_bytes!("../fixtures/storage/sample.png");
pub const JPEG: &[u8] = include_bytes!("../fixtures/storage/sample.jpg");
pub const OGG: &[u8] = include_bytes!("../fixtures/storage/sample.ogg");
pub const XLSX: &[u8] = include_bytes!("../fixtures/storage/sample.xlsx");
pub const DOCM: &[u8] = include_bytes!("../fixtures/storage/sample.docm");
pub const NO_DOCUMENT_ZIP: &[u8] = include_bytes!("../fixtures/storage/no-document.zip");
pub const LYING_DOCX: &[u8] = include_bytes!("../fixtures/storage/lying.docx");

pub const SIGNING_KEY: &[u8] = b"test-signing-key-0123456789abcdef";

/// Every supported kind with its committed sample.
pub const SAMPLES: [(ContentKind, &[u8]); 5] = [
    (ContentKind::Pdf, PDF),
    (ContentKind::Docx, DOCX),
    (ContentKind::Png, PNG),
    (ContentKind::Jpeg, JPEG),
    (ContentKind::Ogg, OGG),
];

/// The bytes that identify each kind: the "signature" a single changed byte must break.
pub fn signature_len(kind: ContentKind) -> usize {
    match kind {
        ContentKind::Pdf => 5,  // %PDF-
        ContentKind::Docx => 4, // PK 03 04
        ContentKind::Png => 8,
        ContentKind::Jpeg => 3,
        ContentKind::Ogg => 5, // OggS and the stream structure version
        ContentKind::Mp4 | ContentKind::Webm => 8,
        ContentKind::Csv | ContentKind::Json => 0, // text has no signature
    }
}

/// Prefixes that make content a candidate for a supported kind.
pub const SIGNATURES: [&[u8]; 5] = [
    b"%PDF-",
    b"\x89PNG\r\n\x1a\n",
    b"\xff\xd8\xff",
    b"OggS",
    b"PK\x03\x04",
];

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn kind() -> impl Strategy<Value = ContentKind> {
    prop::sample::select(ContentKind::ALL.to_vec())
}

pub fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime")
}

/// One backend under test, with a way to see everything it holds for this test.
pub enum Backend {
    Local {
        dir: tempfile::TempDir,
        organization_id: Uuid,
        store: LocalFsObjectStore,
    },
    S3 {
        prefix: S3TestPrefix,
        store: Box<S3ObjectStore>,
    },
}

impl Backend {
    pub fn local(max_object_bytes: u64) -> Self {
        Self::local_with_clock(max_object_bytes, Arc::new(SystemClock))
    }

    pub fn local_with_clock(max_object_bytes: u64, clock: Arc<dyn Clock>) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = LocalFsObjectStore::new(
            dir.path().to_path_buf(),
            Secret::new(SIGNING_KEY.to_vec()),
            max_object_bytes,
            clock,
        );
        Self::Local {
            dir,
            organization_id: Uuid::new_v4(),
            store,
        }
    }

    pub fn s3(max_object_bytes: u64) -> Self {
        Self::s3_with_clock(max_object_bytes, Arc::new(SystemClock))
    }

    pub fn s3_with_clock(max_object_bytes: u64, clock: Arc<dyn Clock>) -> Self {
        let prefix = S3TestPrefix::new();
        let store = S3ObjectStore::new(prefix.settings(), max_object_bytes, clock).expect("store");
        Self::S3 {
            prefix,
            store: Box::new(store),
        }
    }

    pub fn store(&self) -> &dyn ObjectStore {
        match self {
            Self::Local { store, .. } => store,
            Self::S3 { store, .. } => store.as_ref(),
        }
    }

    pub fn key(&self, id: &str) -> ObjectKey {
        match self {
            Self::Local {
                organization_id, ..
            } => ObjectKey::for_organization(*organization_id, "resumes", id).expect("key"),
            Self::S3 { prefix, .. } => prefix.key("resumes", id),
        }
    }

    pub fn unique_key(&self) -> ObjectKey {
        self.key(&Uuid::new_v4().simple().to_string())
    }

    /// Everything stored for this test: every file under the root (temporary files
    /// included), or every version and delete marker under the S3 prefix.
    pub async fn stored(&self) -> Vec<String> {
        match self {
            Self::Local { dir, .. } => files_under(dir.path()),
            Self::S3 { prefix, .. } => prefix
                .versions()
                .await
                .into_iter()
                .map(|(key, version)| format!("{key}@{version}"))
                .collect(),
        }
    }

    /// What is stored for exactly `key`.
    pub async fn stored_for(&self, key: &ObjectKey) -> Vec<String> {
        match self {
            Self::Local { dir, .. } => files_under(dir.path())
                .into_iter()
                .filter(|path| path == key.as_str())
                .collect(),
            Self::S3 { prefix, .. } => prefix
                .versions_under(key.as_str())
                .await
                .into_iter()
                .filter(|(k, _)| k == key.as_str())
                .map(|(key, version)| format!("{key}@{version}"))
                .collect(),
        }
    }
}

/// Every file under `root`, as a path relative to it with `/` separators.
pub fn files_under(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                let relative: PathBuf = path.strip_prefix(root).expect("under root").into();
                out.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// AC 1: each committed sample is accepted, and `head` and `get` describe it exactly.
pub async fn accepts_each_sample(backend: &Backend) {
    for (kind, sample) in SAMPLES {
        let key = backend.unique_key();
        let stored = backend
            .store()
            .put(&key, sample, kind)
            .await
            .unwrap_or_else(|e| panic!("{kind}: {e:?}"));
        assert_eq!(stored.key, key);
        assert_eq!(stored.content_kind, kind);
        assert_eq!(stored.size_bytes, sample.len() as u64);
        assert_eq!(stored.sha256, sha256_hex(sample));

        let head = backend.store().head(&key).await.expect("head");
        assert_eq!(head, stored, "{kind}");
        let content = backend.store().get(&key).await.expect("get");
        assert_eq!(content.object, stored, "{kind}");
        assert_eq!(content.bytes, sample, "{kind}");
    }
}

/// Asserts that a rejected `put` left nothing behind.
pub async fn assert_nothing_stored(backend: &Backend) -> Result<(), TestCaseError> {
    let stored = backend.stored().await;
    prop_assert!(stored.is_empty(), "left behind: {:?}", stored);
    Ok(())
}

/// AC 2.
pub async fn unsupported_content_is_rejected(
    backend: &Backend,
    bytes: Vec<u8>,
    declared: ContentKind,
) -> Result<(), TestCaseError> {
    let key = backend.unique_key();
    let result = backend.store().put(&key, &bytes, declared).await;
    prop_assert_eq!(result, Err(StorageError::UnsupportedContent));
    assert_nothing_stored(backend).await
}

/// AC 3.
pub async fn a_changed_signature_byte_is_rejected(
    backend: &Backend,
    kind: ContentKind,
    sample: &[u8],
    index: usize,
    replacement: u8,
) -> Result<(), TestCaseError> {
    let mut bytes = sample.to_vec();
    prop_assume!(bytes[index] != replacement);
    bytes[index] = replacement;
    let key = backend.unique_key();
    let result = backend.store().put(&key, &bytes, kind).await;
    prop_assert!(
        matches!(
            result,
            Err(StorageError::UnsupportedContent | StorageError::ContentMismatch { .. })
        ),
        "{kind} byte {index} -> {replacement:#04x}: {result:?}"
    );
    assert_nothing_stored(backend).await
}

/// AC 4.
pub async fn a_declared_kind_that_differs_is_a_mismatch(
    backend: &Backend,
    declared: ContentKind,
    actual: ContentKind,
) -> Result<(), TestCaseError> {
    prop_assume!(declared != actual);
    let sample = SAMPLES
        .iter()
        .find(|(kind, _)| *kind == actual)
        .expect("sample")
        .1;
    let key = backend.unique_key();
    let result = backend.store().put(&key, sample, declared).await;
    prop_assert_eq!(
        result,
        Err(StorageError::ContentMismatch {
            declared,
            detected: actual,
        })
    );
    assert_nothing_stored(backend).await
}

/// The object size limit of the backend [`other_files_are_rejected`] runs on.
pub const AC5_LIMIT: u64 = 4096;

/// A valid PDF (the sample plus trailing whitespace) of exactly `len` bytes.
pub fn pdf_of_len(len: u64) -> Vec<u8> {
    let mut pdf = PDF.to_vec();
    pdf.resize(usize::try_from(len).unwrap(), b'\n');
    pdf
}

/// AC 5. The backend's limit must be [`AC5_LIMIT`].
pub async fn other_files_are_rejected(backend: &Backend) {
    let over = pdf_of_len(AC5_LIMIT + 1);
    let cases: [(&str, &[u8], ContentKind, StorageError); 5] = [
        (
            "xlsx",
            XLSX,
            ContentKind::Docx,
            StorageError::UnsupportedContent,
        ),
        (
            "docm",
            DOCM,
            ContentKind::Docx,
            StorageError::UnsupportedContent,
        ),
        (
            "zip without word/document.xml",
            NO_DOCUMENT_ZIP,
            ContentKind::Docx,
            StorageError::UnsupportedContent,
        ),
        ("empty", b"", ContentKind::Pdf, StorageError::Empty),
        (
            "one byte over the limit",
            &over,
            ContentKind::Pdf,
            StorageError::TooLarge { limit: AC5_LIMIT },
        ),
    ];
    for (name, bytes, declared, expected) in cases {
        let key = backend.unique_key();
        let result = backend.store().put(&key, bytes, declared).await;
        assert_eq!(result, Err(expected), "{name}");
        assert_eq!(backend.stored().await, Vec::<String>::new(), "{name}");
    }
    // Exactly at the limit is accepted.
    let key = backend.unique_key();
    backend
        .store()
        .put(&key, &pdf_of_len(AC5_LIMIT), ContentKind::Pdf)
        .await
        .expect("a file exactly at the limit");
}

/// AC 7, including two writers racing on one key.
pub async fn an_existing_key_is_never_overwritten(backend: &Backend) {
    let key = backend.unique_key();
    backend
        .store()
        .put(&key, PDF, ContentKind::Pdf)
        .await
        .expect("first put");
    assert_eq!(
        backend.store().put(&key, PNG, ContentKind::Png).await,
        Err(StorageError::AlreadyExists)
    );
    assert_eq!(
        backend.store().put(&key, PDF, ContentKind::Pdf).await,
        Err(StorageError::AlreadyExists)
    );
    let content = backend.store().get(&key).await.expect("get");
    assert_eq!(content.bytes, PDF);
    assert_eq!(content.object.content_kind, ContentKind::Pdf);
    assert_eq!(backend.stored_for(&key).await.len(), 1);

    for _ in 0..5 {
        let key = backend.unique_key();
        let (a, b) = tokio::join!(
            backend.store().put(&key, PDF, ContentKind::Pdf),
            backend.store().put(&key, PNG, ContentKind::Png),
        );
        let winners = [&a, &b].iter().filter(|r| r.is_ok()).count();
        assert_eq!(winners, 1, "{a:?} {b:?}");
        let loser = if a.is_ok() { &b } else { &a };
        assert_eq!(loser, &Err(StorageError::AlreadyExists));
        let winner = if a.is_ok() {
            (PDF, ContentKind::Pdf)
        } else {
            (PNG, ContentKind::Png)
        };
        let content = backend.store().get(&key).await.expect("get");
        assert_eq!(content.bytes, winner.0);
        assert_eq!(content.object.content_kind, winner.1);
        assert_eq!(backend.stored_for(&key).await.len(), 1);
    }
    if let Backend::Local { dir, .. } = backend {
        assert!(
            files_under(dir.path()).iter().all(|f| !f.ends_with(".tmp")),
            "a temporary file was left behind"
        );
    }
}

/// Missing keys and out-of-range lifetimes.
pub async fn missing_objects_and_bad_ttls(backend: &Backend) {
    let missing = backend.unique_key();
    assert_eq!(
        backend.store().head(&missing).await,
        Err(StorageError::NotFound)
    );
    assert_eq!(
        backend.store().get(&missing).await.map(|c| c.object),
        Err(StorageError::NotFound)
    );
    assert_eq!(
        backend
            .store()
            .signed_download_url(&missing, Duration::from_secs(60))
            .await,
        Err(StorageError::NotFound)
    );
    let key = backend.unique_key();
    backend
        .store()
        .put(&key, PNG, ContentKind::Png)
        .await
        .expect("put");
    for ttl in [
        Duration::ZERO,
        Duration::from_millis(500),
        Duration::from_secs(3601),
    ] {
        assert_eq!(
            backend.store().signed_download_url(&key, ttl).await,
            Err(StorageError::InvalidTtl),
            "{ttl:?}"
        );
    }
}

/// AC 11, for what both backends share. Returns the URL signed before the delete.
pub async fn delete_permanently_erases_the_object(backend: &Backend) -> (ObjectKey, String) {
    let key = backend.unique_key();
    backend
        .store()
        .put(&key, JPEG, ContentKind::Jpeg)
        .await
        .expect("put");
    let url = backend
        .store()
        .signed_download_url(&key, Duration::from_secs(600))
        .await
        .expect("signed url")
        .url;
    let receipt = backend
        .store()
        .delete_permanently(&key)
        .await
        .expect("delete");
    assert_eq!(receipt.key, key);
    assert_eq!(
        backend.store().head(&key).await,
        Err(StorageError::NotFound)
    );
    assert_eq!(
        backend.store().get(&key).await.map(|c| c.object),
        Err(StorageError::NotFound)
    );
    assert_eq!(backend.stored_for(&key).await, Vec::<String>::new());
    let again = backend
        .store()
        .delete_permanently(&key)
        .await
        .expect("deleting again succeeds");
    assert_eq!(again.key, key);
    let never = backend.unique_key();
    backend
        .store()
        .delete_permanently(&never)
        .await
        .expect("deleting a key that never existed succeeds");
    (key, url)
}
