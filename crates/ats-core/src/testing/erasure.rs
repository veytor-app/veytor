//! Test support for erasure (consent and privacy spec §7.6): a candidate data provider that
//! keeps one stored file per candidate, a provider that fails on demand, and an object store that
//! fails on demand.
//!
//! No module of this epic stores files about candidates yet; [`CandidateFiles`] stands in for the
//! later epics that will, so the tests can prove that erasure queues and deletes their objects.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Map;

use crate::ids::CandidateId;
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PROVIDERS, PrivacyError,
};
use crate::storage::{
    BackendFailure, BoxFuture, ContentKind, ErasureReceipt, ObjectContent, ObjectKey, ObjectStore,
    SignedUrl, StorageError, StoredObject,
};
use crate::tenancy::TenantTx;

type AssessmentUpdate = (String, [uuid::Uuid; 3]);

tokio::task_local! {
    static ASSESSMENT_UPDATES: std::cell::RefCell<Vec<AssessmentUpdate>>;
}

/// Observe the actual assessment erasure statement and ordered UUID parameters
/// in this task only, without relaxing tenant filters or recording candidate data.
pub async fn trace_assessment_update<T>(
    operation: impl Future<Output = T>,
) -> (T, Vec<AssessmentUpdate>) {
    ASSESSMENT_UPDATES
        .scope(std::cell::RefCell::default(), async {
            let result = operation.await;
            (result, ASSESSMENT_UPDATES.with(|updates| updates.take()))
        })
        .await
}

pub(crate) fn record_assessment_update(sql: &str, bindings: [uuid::Uuid; 3]) {
    let _ = ASSESSMENT_UPDATES
        .try_with(|updates| updates.borrow_mut().push((sql.to_owned(), bindings)));
}

/// The namespace of [`CandidateFiles`]' objects.
pub const FILES_NAMESPACE: &str = "candidate-files";

/// The key of the one file [`CandidateFiles`] keeps for `candidate` of `organization_id`. Holds
/// IDs only, as every object key does.
pub fn candidate_file_key(organization_id: uuid::Uuid, candidate: CandidateId) -> ObjectKey {
    ObjectKey::for_organization(organization_id, FILES_NAMESPACE, &candidate.to_string())
        .expect("a valid object key")
}

/// A PDF whose text is `text`: a file the stores accept.
pub fn pdf_with(text: &str) -> Vec<u8> {
    format!("%PDF-1.4\n% {text}\n%%EOF\n").into_bytes()
}

/// A provider that claims one stored file per candidate, under [`candidate_file_key`]. Its erase
/// returns that key; deleting a key with no object counts as done, so it need not check.
#[derive(Debug, Default)]
pub struct CandidateFiles;

impl CandidateDataProvider for CandidateFiles {
    fn tables(&self) -> &'static [&'static str] {
        &[]
    }

    fn export<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _candidate: &'a CandidateRef,
        _audience: &'a crate::privacy::ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async { Ok(Map::new()) })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        let organization = tx.organization_id().as_uuid();
        Box::pin(async move {
            Ok(vec![candidate_file_key(
                organization,
                candidate.candidate_id,
            )])
        })
    }
}

/// A provider that fails the erase of the candidates it was told to, while armed: a crash in the
/// middle of an erasure or a sweeper batch.
#[derive(Debug, Default)]
pub struct FailingProvider {
    armed: AtomicBool,
    candidates: Mutex<Vec<CandidateId>>,
}

impl FailingProvider {
    /// Every later erase of `candidate` fails until [`Self::disarm`].
    pub fn fail_for(&self, candidate: CandidateId) {
        self.candidates.lock().expect("lock").push(candidate);
        self.armed.store(true, Ordering::SeqCst);
    }

    pub fn disarm(&self) {
        self.armed.store(false, Ordering::SeqCst);
        self.candidates.lock().expect("lock").clear();
    }
}

impl CandidateDataProvider for FailingProvider {
    fn tables(&self) -> &'static [&'static str] {
        &[]
    }

    fn export<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _candidate: &'a CandidateRef,
        _audience: &'a crate::privacy::ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async { Ok(Map::new()) })
    }

    fn erase<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        let fail = self.armed.load(Ordering::SeqCst)
            && self
                .candidates
                .lock()
                .expect("lock")
                .contains(&candidate.candidate_id);
        Box::pin(async move {
            if fail {
                return Err(PrivacyError::Database(crate::db::DbError::Query(
                    "the test provider failed on purpose".into(),
                )));
            }
            Ok(Vec::new())
        })
    }
}

/// The registered providers followed by `extra`, for `Erasure::with_test_providers`.
pub fn providers_with(
    extra: Vec<&'static dyn CandidateDataProvider>,
) -> &'static [&'static dyn CandidateDataProvider] {
    let mut providers: Vec<&'static dyn CandidateDataProvider> = PROVIDERS.to_vec();
    providers.extend(extra);
    Box::leak(providers.into_boxed_slice())
}

/// An object store that passes every call to `inner`, except `delete_permanently` while
/// [`Self::fail_deletes`] is on, or of the key [`Self::fail_deletes_of`] names.
#[derive(Debug)]
pub struct FlakyStore {
    inner: Arc<dyn ObjectStore>,
    fail_deletes: AtomicBool,
    fail_key: Mutex<Option<ObjectKey>>,
}

impl FlakyStore {
    pub fn new(inner: Arc<dyn ObjectStore>) -> Self {
        Self {
            inner,
            fail_deletes: AtomicBool::new(false),
            fail_key: Mutex::new(None),
        }
    }

    pub fn fail_deletes(&self, fail: bool) {
        self.fail_deletes.store(fail, Ordering::SeqCst);
    }

    /// Fails every deletion of `key` only, or of no key with `None`.
    pub fn fail_deletes_of(&self, key: Option<ObjectKey>) {
        *self.fail_key.lock().expect("lock") = key;
    }
}

impl ObjectStore for FlakyStore {
    fn put<'a>(
        &'a self,
        key: &'a ObjectKey,
        bytes: &'a [u8],
        declared: ContentKind,
    ) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        self.inner.put(key, bytes, declared)
    }

    fn put_stream<'a>(
        &'a self,
        key: &'a ObjectKey,
        kind: ContentKind,
        limit: u64,
        stream: crate::storage::ObjectStream<'a>,
    ) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        self.inner.put_stream(key, kind, limit, stream)
    }
    fn get_range<'a>(
        &'a self,
        key: &'a ObjectKey,
        first: u64,
        last: u64,
    ) -> BoxFuture<'a, Result<Vec<u8>, crate::storage::RangeError>> {
        self.inner.get_range(key, first, last)
    }

    fn get<'a>(&'a self, key: &'a ObjectKey) -> BoxFuture<'a, Result<ObjectContent, StorageError>> {
        self.inner.get(key)
    }

    fn head<'a>(&'a self, key: &'a ObjectKey) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        self.inner.head(key)
    }

    fn signed_download_url<'a>(
        &'a self,
        key: &'a ObjectKey,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<SignedUrl, StorageError>> {
        self.inner.signed_download_url(key, ttl)
    }

    fn delete_permanently<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> BoxFuture<'a, Result<ErasureReceipt, StorageError>> {
        let stuck = self.fail_key.lock().expect("lock").as_ref() == Some(key);
        if stuck || self.fail_deletes.load(Ordering::SeqCst) {
            return Box::pin(async { Err(StorageError::Backend(BackendFailure::Unreachable)) });
        }
        self.inner.delete_permanently(key)
    }

    fn check_ready(&self) -> BoxFuture<'_, Result<(), StorageError>> {
        self.inner.check_ready()
    }
}
