//! One deleter per object (offers and onboarding spec §7.17): the due runner and an erasure's
//! job claim both the intent and the key. A worker skips intents held by another worker or
//! already consumed, so a replacement at a reused key waits for that key's later intent.
//!
//! Each test forces the interleaving with a store that holds one worker inside a deletion until
//! the test releases it; nothing waits on time.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::OrganizationId;
use ats_core::privacy::jobs::{self, DeleteDueObjects, DeleteObjects, PrivacyJobFailed};
use ats_core::repo::object_deletions::{self, DeletionReason, Due, DueClock, NewDeletion};
use ats_core::secret::Secret;
use ats_core::storage::{
    BoxFuture, ContentKind, ErasureReceipt, LocalFsObjectStore, ObjectContent, ObjectKey,
    ObjectStore, SignedUrl, StorageError, StoredObject,
};
use ats_core::testing::erasure::pdf_with;
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use tokio::sync::oneshot;
use uuid::Uuid;

const T0: &str = "2026-03-02T09:00:00Z";

fn minutes(n: i64) -> Timestamp {
    T0.parse::<Timestamp>().unwrap() + SignedDuration::from_mins(n)
}

fn at(n: i64) -> DueClock {
    DueClock::Injected(Arc::new(ManualClock::new(minutes(n))))
}

async fn migrated() -> (TestDatabase, PgPool) {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (test_db, pool)
}

fn key(org: OrganizationId) -> ObjectKey {
    ObjectKey::for_organization(org.as_uuid(), "documents", &Uuid::new_v4().to_string()).unwrap()
}

/// Queues `deletion` as written at `written` minutes after T0.
async fn schedule(pool: &PgPool, org: OrganizationId, deletion: NewDeletion<'_>, written: i64) {
    let mut tx = testing::tenant_tx(pool, org).await;
    object_deletions::schedule(&mut tx, &deletion, minutes(written))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

fn intent(key: &ObjectKey, due: Due, request: Option<Uuid>) -> NewDeletion<'_> {
    NewDeletion {
        object_key: key,
        reason: if request.is_some() {
            DeletionReason::Erasure
        } else {
            DeletionReason::Superseded
        },
        erasure_request_id: request,
        due,
    }
}

/// The remaining rows of `org`: each key and due time, oldest first.
async fn rows_of(pool: &PgPool, org: OrganizationId) -> Vec<(String, Timestamp)> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT object_key, (extract(epoch FROM due_at) * 1000000)::bigint
         FROM object_deletions WHERE organization_id = $1 ORDER BY due_at, object_key",
    )
    .bind(org.as_uuid())
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    rows.into_iter()
        .map(|(key, at)| (key, Timestamp::from_microsecond(at).unwrap()))
        .collect()
}

/// A completed erasure request of a new candidate.
async fn erasure_request(pool: &PgPool, org: OrganizationId) -> Uuid {
    let unit = testing::create_business_unit(pool, org, "claims").await;
    let owner = testing::insert_user(pool, org, "owner@claims.example", OrgRole::Owner, None).await;
    let candidate = testing::insert_candidate(
        pool,
        org,
        unit,
        owner,
        "Erased",
        "erased@claims.example",
        minutes(-60),
    )
    .await;
    let id = Uuid::new_v4();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO privacy_requests (id, organization_id, business_unit_id, candidate_id, kind,
             status, requested_by, due_at, created_at, completed_at)
         VALUES ($1, $2, $3, $4, 'erasure', 'completed', 'staff', to_timestamp($5::float8 / 1e6),
             to_timestamp($5::float8 / 1e6), to_timestamp($5::float8 / 1e6))",
    )
    .bind(id)
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(minutes(-2).as_microsecond())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

/// Where a held deletion stands: the store tells the test when a worker entered the deletion,
/// and the worker goes on when the test releases it.
#[derive(Debug)]
struct Hold {
    key: ObjectKey,
    entered: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
}

/// An object store that passes every call to `inner`, and holds the first deletion of one key
/// until the test releases it.
#[derive(Debug)]
struct HoldingStore {
    inner: Arc<dyn ObjectStore>,
    hold: Mutex<Option<Hold>>,
    /// Set to make every deletion fail, after it read the database time through this pool.
    failing: Mutex<Option<PgPool>>,
    /// The database time of the last failed deletion, in microseconds.
    failed_at: Mutex<Option<i64>>,
    /// Keys whose deletion fails.
    broken: Mutex<Vec<ObjectKey>>,
    /// The key of every deletion asked for, in order.
    calls: Mutex<Vec<ObjectKey>>,
}

impl HoldingStore {
    fn new(root: &std::path::Path) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(LocalFsObjectStore::new(
                root.to_path_buf(),
                Secret::new(vec![7; 32]),
                1024 * 1024,
                Arc::new(ManualClock::new(minutes(0))),
            )),
            hold: Mutex::new(None),
            failing: Mutex::new(None),
            failed_at: Mutex::new(None),
            broken: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
        })
    }

    /// Holds the next deletion of `key`. The first receiver resolves once a worker is inside it;
    /// sending on the returned sender lets that worker go on.
    fn hold_deletion_of(&self, key: &ObjectKey) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, on_entry) = oneshot::channel();
        let (release, on_release) = oneshot::channel();
        *self.hold.lock().unwrap() = Some(Hold {
            key: key.clone(),
            entered,
            release: on_release,
        });
        (on_entry, release)
    }

    fn calls(&self) -> Vec<ObjectKey> {
        self.calls.lock().unwrap().clone()
    }

    async fn bytes(&self, key: &ObjectKey) -> Result<Vec<u8>, StorageError> {
        self.inner.get(key).await.map(|content| content.bytes)
    }
}

impl ObjectStore for HoldingStore {
    fn put<'a>(
        &'a self,
        key: &'a ObjectKey,
        bytes: &'a [u8],
        declared: ContentKind,
    ) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        self.inner.put(key, bytes, declared)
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
        Box::pin(async move {
            self.calls.lock().unwrap().push(key.clone());
            let held = {
                let mut hold = self.hold.lock().unwrap();
                match hold.as_ref() {
                    Some(held) if &held.key == key => hold.take(),
                    _ => None,
                }
            };
            if let Some(held) = held {
                held.entered.send(()).unwrap();
                held.release.await.unwrap();
            }
            let failing = self.failing.lock().unwrap().clone();
            if let Some(pool) = failing {
                let read: i64 = sqlx::query_scalar(
                    "SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint",
                )
                .fetch_one(&pool)
                .await
                .unwrap();
                *self.failed_at.lock().unwrap() = Some(read);
                return Err(StorageError::NotFound);
            }
            if self.broken.lock().unwrap().contains(key) {
                return Err(StorageError::NotFound);
            }
            self.inner.delete_permanently(key).await
        })
    }

    fn check_ready(&self) -> BoxFuture<'_, Result<(), StorageError>> {
        self.inner.check_ready()
    }
}

/// Puts a document at `key` that says `text`.
async fn put(store: &HoldingStore, key: &ObjectKey, text: &str) {
    store
        .put(key, &pdf_with(text), ContentKind::Pdf)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_failed_deletion_waits_its_full_delay_after_the_storage_call() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "slow-failure").await;
    let root = tempfile::tempdir().unwrap();
    let store = HoldingStore::new(root.path());
    let object = key(org);
    schedule(&pool, org, intent(&object, Due::AtOnce, None), 0).await;
    *store.failing.lock().unwrap() = Some(pool.clone());

    let input = DeleteDueObjects {
        organization_id: org.as_uuid(),
    };
    assert!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &DueClock::Database, input)
            .await
            .is_err()
    );

    let failed_at = store.failed_at.lock().unwrap().expect("a deletion ran");
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let next: i64 = sqlx::query_scalar(
        "SELECT (extract(epoch FROM next_attempt_at) * 1000000)::bigint
         FROM object_deletions WHERE organization_id = $1",
    )
    .bind(org.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let delay = object_deletions::FIRST_RETRY_DELAY.as_micros() as i64;
    assert!(
        next >= failed_at + delay,
        "next attempt {next} is under {delay} us after the failure at {failed_at}"
    );
}

#[tokio::test]
async fn a_stale_due_run_never_deletes_a_replacement_before_its_own_intent_is_due() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "stale-due-run").await;
    let root = tempfile::tempdir().unwrap();
    let store = HoldingStore::new(root.path());
    let (first, shared) = (key(org), key(org));
    put(&store, &first, "first").await;
    put(&store, &shared, "original").await;
    // `first` comes first in every run; `shared` has two intents, now and 30 minutes later.
    for (object, due) in [(&first, -1), (&shared, 0), (&shared, 30)] {
        schedule(&pool, org, intent(object, Due::At(minutes(due)), None), -10).await;
    }
    let input = DeleteDueObjects {
        organization_id: org.as_uuid(),
    };

    // The second run reads both due rows, then stops inside the deletion of `first`.
    let (entered, release) = store.hold_deletion_of(&first);
    let second = tokio::spawn({
        let (pool, store) = (pool.clone(), store.clone());
        async move { jobs::delete_due_objects(&pool, Some(store.as_ref()), &at(1), input).await }
    });
    entered.await.unwrap();

    // Meanwhile the first run skips `first`, which the second run holds, and deletes `shared`
    // and its due row.
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &at(1), input).await,
        Ok(1)
    );
    assert!(matches!(
        store.bytes(&shared).await,
        Err(StorageError::NotFound)
    ));

    // A replacement is written at the reused key, before its later intent is due.
    put(&store, &shared, "replacement").await;

    // The second run goes on from its stale read: it deletes `first` and skips the row of
    // `shared` that is already gone, so the replacement stays.
    release.send(()).unwrap();
    assert_eq!(second.await.unwrap(), Ok(1));
    assert!(matches!(
        store.bytes(&first).await,
        Err(StorageError::NotFound)
    ));
    assert_eq!(store.bytes(&shared).await.unwrap(), pdf_with("replacement"));
    assert_eq!(
        rows_of(&pool, org).await,
        vec![(shared.as_str().to_owned(), minutes(30))]
    );

    // At the later due time the replacement goes, and no row remains.
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &at(30), input).await,
        Ok(1)
    );
    assert!(matches!(
        store.bytes(&shared).await,
        Err(StorageError::NotFound)
    ));
    assert!(rows_of(&pool, org).await.is_empty());
}

#[tokio::test]
async fn a_due_run_settles_same_deadline_rows_before_a_stale_erasure_job_resumes() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "stale-erasure").await;
    let request = erasure_request(&pool, org).await;
    let root = tempfile::tempdir().unwrap();
    let store = HoldingStore::new(root.path());
    let (first, shared) = (key(org), key(org));
    put(&store, &first, "first").await;
    put(&store, &shared, "original").await;
    // The erasure queued both objects at once. One standalone intent shares the deadline
    // for `shared` and sorts before its linked row. Another is due 30 minutes later.
    schedule(&pool, org, intent(&first, Due::AtOnce, Some(request)), -1).await;
    schedule(&pool, org, intent(&shared, Due::AtOnce, Some(request)), 0).await;
    schedule(&pool, org, intent(&shared, Due::At(minutes(0)), None), -1).await;
    schedule(&pool, org, intent(&shared, Due::At(minutes(30)), None), 0).await;

    // The erasure's job reads both of its rows, then stops inside the deletion of `first`.
    let (entered, release) = store.hold_deletion_of(&first);
    let erasure_job = tokio::spawn({
        let (pool, store) = (pool.clone(), store.clone());
        async move {
            jobs::delete_objects(
                &pool,
                Some(store.as_ref()),
                DeleteObjects {
                    organization_id: org.as_uuid(),
                    erasure_request_id: request,
                },
            )
            .await
        }
    });
    entered.await.unwrap();

    // The due run skips `first`, which the erasure's job holds, and deletes `shared`.
    let input = DeleteDueObjects {
        organization_id: org.as_uuid(),
    };
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &at(1), input).await,
        Ok(1)
    );
    put(&store, &shared, "replacement").await;

    // The erasure's job goes on: `first` goes, the replacement stays.
    release.send(()).unwrap();
    assert_eq!(erasure_job.await.unwrap(), Ok(1));
    assert!(matches!(
        store.bytes(&first).await,
        Err(StorageError::NotFound)
    ));
    assert_eq!(store.bytes(&shared).await.unwrap(), pdf_with("replacement"));
    assert_eq!(
        rows_of(&pool, org).await,
        vec![(shared.as_str().to_owned(), minutes(30))]
    );

    assert_eq!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &at(30), input).await,
        Ok(1)
    );
    assert!(matches!(
        store.bytes(&shared).await,
        Err(StorageError::NotFound)
    ));
    assert!(rows_of(&pool, org).await.is_empty());
}

#[tokio::test]
async fn an_erasure_job_serializes_the_key_and_settles_only_its_deadline() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "shared-key").await;
    let request = erasure_request(&pool, org).await;
    let root = tempfile::tempdir().unwrap();
    let store = HoldingStore::new(root.path());
    let shared = key(org);
    put(&store, &shared, "original").await;
    schedule(&pool, org, intent(&shared, Due::AtOnce, Some(request)), 0).await;
    schedule(&pool, org, intent(&shared, Due::At(minutes(0)), None), 0).await;
    schedule(&pool, org, intent(&shared, Due::At(minutes(1)), None), 0).await;

    let (entered, release) = store.hold_deletion_of(&shared);
    let erasure_job = tokio::spawn({
        let (pool, store) = (pool.clone(), store.clone());
        async move {
            jobs::delete_objects(
                &pool,
                Some(store.as_ref()),
                DeleteObjects {
                    organization_id: org.as_uuid(),
                    erasure_request_id: request,
                },
            )
            .await
        }
    });
    entered.await.unwrap();

    let due_input = DeleteDueObjects {
        organization_id: org.as_uuid(),
    };
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &at(1), due_input).await,
        Ok(0)
    );
    assert_eq!(store.bytes(&shared).await.unwrap(), pdf_with("original"));
    assert_eq!(rows_of(&pool, org).await.len(), 3);

    release.send(()).unwrap();
    assert_eq!(erasure_job.await.unwrap(), Ok(1));
    put(&store, &shared, "replacement").await;
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &at(0), due_input).await,
        Ok(0)
    );
    assert_eq!(store.bytes(&shared).await.unwrap(), pdf_with("replacement"));
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &at(1), due_input).await,
        Ok(1)
    );
    assert!(matches!(
        store.bytes(&shared).await,
        Err(StorageError::NotFound)
    ));
    assert!(rows_of(&pool, org).await.is_empty());
}

#[tokio::test]
async fn a_due_run_progresses_past_a_full_page_of_held_rows() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "held-page").await;
    let root = tempfile::tempdir().unwrap();
    let store = HoldingStore::new(root.path());
    let later = key(org);
    put(&store, &later, "later").await;
    for _ in 0..jobs::DUE_DELETION_BATCH {
        schedule(&pool, org, intent(&key(org), Due::At(minutes(0)), None), 0).await;
    }
    schedule(&pool, org, intent(&later, Due::At(minutes(1)), None), 0).await;

    let mut held = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *held)
        .await
        .unwrap();
    let locked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM object_deletions WHERE organization_id = $1 AND object_key <> $2
         FOR UPDATE",
    )
    .bind(org.as_uuid())
    .bind(later.as_str())
    .fetch_all(&mut *held)
    .await
    .unwrap();
    assert_eq!(locked.len(), jobs::DUE_DELETION_BATCH as usize);

    let input = DeleteDueObjects {
        organization_id: org.as_uuid(),
    };
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &at(1), input).await,
        Ok(1)
    );
    assert!(matches!(
        store.bytes(&later).await,
        Err(StorageError::NotFound)
    ));
    assert_eq!(rows_of(&pool, org).await.len(), locked.len());

    held.rollback().await.unwrap();
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &at(1), input).await,
        Ok(jobs::DUE_DELETION_BATCH as u64)
    );
    assert!(rows_of(&pool, org).await.is_empty());
}

/// Every row's failed attempts and whether its next attempt is still ahead, oldest first.
async fn waits_of(pool: &PgPool, org: OrganizationId) -> Vec<(i32, bool)> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let waits = sqlx::query_as(
        "SELECT attempts, COALESCE(next_attempt_at > clock_timestamp(), false)
         FROM object_deletions WHERE organization_id = $1 ORDER BY due_at, created_at, id",
    )
    .bind(org.as_uuid())
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    waits
}

/// An injected clock past the first retry delay of a failure recorded on the database clock.
fn after_the_first_wait() -> DueClock {
    DueClock::Injected(Arc::new(ManualClock::new(
        Timestamp::now() + SignedDuration::from_mins(5),
    )))
}

#[tokio::test]
async fn an_erasure_job_goes_past_a_failed_deletion_and_then_waits_for_its_next_attempt() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "erasure-partial").await;
    let request = erasure_request(&pool, org).await;
    let root = tempfile::tempdir().unwrap();
    let store = HoldingStore::new(root.path());
    let keys = [key(org), key(org), key(org)];
    for (written, object) in (-3..).zip(&keys) {
        put(&store, object, "erased").await;
        schedule(
            &pool,
            org,
            intent(object, Due::AtOnce, Some(request)),
            written,
        )
        .await;
    }
    store.broken.lock().unwrap().push(keys[0].clone());
    let input = DeleteObjects {
        organization_id: org.as_uuid(),
        erasure_request_id: request,
    };

    // The run deletes the objects after the failed one, records the failure and reports it.
    assert_eq!(
        jobs::delete_objects(&pool, Some(store.as_ref()), input).await,
        Err(PrivacyJobFailed::ObjectStore)
    );
    assert_eq!(store.calls(), keys);
    for gone in &keys[1..] {
        assert!(matches!(
            store.bytes(gone).await,
            Err(StorageError::NotFound)
        ));
    }
    assert_eq!(waits_of(&pool, org).await, vec![(1, true)]);

    // The retry before the next attempt time makes no storage call and succeeds.
    store.broken.lock().unwrap().clear();
    assert_eq!(
        jobs::delete_objects(&pool, Some(store.as_ref()), input).await,
        Ok(0)
    );
    assert_eq!(store.calls().len(), 3);
    assert_eq!(waits_of(&pool, org).await, vec![(1, true)]);

    // The due run deletes the object once that time has come.
    let due = DeleteDueObjects {
        organization_id: org.as_uuid(),
    };
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &after_the_first_wait(), due).await,
        Ok(1)
    );
    assert!(rows_of(&pool, org).await.is_empty());
}

#[tokio::test]
async fn an_erasure_job_waits_after_a_failure_of_the_due_run() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "due-then-erasure").await;
    let request = erasure_request(&pool, org).await;
    let root = tempfile::tempdir().unwrap();
    let store = HoldingStore::new(root.path());
    let object = key(org);
    put(&store, &object, "erased").await;
    schedule(&pool, org, intent(&object, Due::AtOnce, Some(request)), 0).await;
    store.broken.lock().unwrap().push(object.clone());
    let due = DeleteDueObjects {
        organization_id: org.as_uuid(),
    };
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &DueClock::Database, due).await,
        Err(PrivacyJobFailed::DueObjectStore)
    );
    store.broken.lock().unwrap().clear();

    let input = DeleteObjects {
        organization_id: org.as_uuid(),
        erasure_request_id: request,
    };
    assert_eq!(
        jobs::delete_objects(&pool, Some(store.as_ref()), input).await,
        Ok(0)
    );
    assert_eq!(store.calls().len(), 1, "only the due run called storage");
    assert_eq!(waits_of(&pool, org).await, vec![(1, true)]);

    assert_eq!(
        jobs::delete_due_objects(&pool, Some(store.as_ref()), &after_the_first_wait(), due).await,
        Ok(1)
    );
    assert!(rows_of(&pool, org).await.is_empty());
}

#[tokio::test]
async fn an_erasure_job_does_not_claim_a_row_that_began_to_wait_after_it_was_read() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "late-wait").await;
    let request = erasure_request(&pool, org).await;
    let root = tempfile::tempdir().unwrap();
    let store = HoldingStore::new(root.path());
    let (first, second) = (key(org), key(org));
    put(&store, &first, "first").await;
    put(&store, &second, "second").await;
    schedule(&pool, org, intent(&first, Due::AtOnce, Some(request)), -1).await;
    schedule(&pool, org, intent(&second, Due::AtOnce, Some(request)), 0).await;

    // The job reads both rows, then stops inside the deletion of `first`.
    let (entered, release) = store.hold_deletion_of(&first);
    let erasure_job = tokio::spawn({
        let (pool, store) = (pool.clone(), store.clone());
        async move {
            jobs::delete_objects(
                &pool,
                Some(store.as_ref()),
                DeleteObjects {
                    organization_id: org.as_uuid(),
                    erasure_request_id: request,
                },
            )
            .await
        }
    });
    entered.await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE object_deletions SET attempts = 1, next_attempt_at = now() + interval '1 hour'
         WHERE organization_id = $1 AND object_key = $2",
    )
    .bind(org.as_uuid())
    .bind(second.as_str())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    release.send(()).unwrap();
    assert_eq!(erasure_job.await.unwrap(), Ok(1));
    assert_eq!(store.calls(), [first]);
    assert_eq!(store.bytes(&second).await.unwrap(), pdf_with("second"));
    assert_eq!(rows_of(&pool, org).await.len(), 1);
}
