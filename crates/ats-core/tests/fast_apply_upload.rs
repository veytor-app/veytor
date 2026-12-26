//! The upload step of a public application (career-site-and-fast-apply §§5.11, 7.6).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ats_core::ai::{BoxFuture, Clock, ManualClock, SystemClock};
use ats_core::db;
use ats_core::fast_apply::upload::{
    self, Admission, AdmissionConfigError, AdmissionSettings, Limits, Permit, STAFF_WAITING_PLACES,
    STAFF_WAITING_PLACES_PER_ORGANIZATION, UPLOAD_WAIT, Upload, UploadError, WAITING_PLACES,
    WAITING_PLACES_PER_ORGANIZATION,
};
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::secret::Secret;
use ats_core::storage::{ContentKind, LocalFsObjectStore, ObjectStore, StorageError};
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use sqlx::PgPool;
use tokio::task::JoinHandle;
use tokio::time::Instant;

const AT: &str = "2026-01-01T09:00:00Z";
const PDF: &[u8] = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n";

fn now() -> Timestamp {
    AT.parse().unwrap()
}

fn clock() -> ManualClock {
    ManualClock::new(now())
}

/// Reads `now()` once, then `late` after it: the write is about to start that much later.
struct LateStart {
    read: AtomicBool,
    late: SignedDuration,
}

impl Clock for LateStart {
    fn now(&self) -> Timestamp {
        if self.read.swap(true, Ordering::SeqCst) {
            now() + self.late
        } else {
            now()
        }
    }

    fn sleep(&self, _duration: Duration) -> BoxFuture<'_, ()> {
        Box::pin(std::future::pending())
    }
}

fn starting_after(late: SignedDuration) -> LateStart {
    LateStart {
        read: AtomicBool::new(false),
        late,
    }
}

struct Fixture {
    _database: TestDatabase,
    root: tempfile::TempDir,
    pool: PgPool,
    store: LocalFsObjectStore,
    org: OrganizationId,
    unit: BusinessUnitId,
}

async fn fixture() -> Fixture {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "upload").await;
    let root = tempfile::tempdir().unwrap();
    let store = LocalFsObjectStore::new(
        root.path().to_owned(),
        Secret::new(vec![1; 32]),
        10 * 1024 * 1024,
        Arc::new(SystemClock),
    );
    Fixture {
        _database: database,
        root,
        pool,
        store,
        org,
        unit,
    }
}

impl Fixture {
    fn upload<'a>(&self, bytes: &'a [u8]) -> Upload<'a> {
        Upload {
            organization: self.org,
            business_unit_id: self.unit,
            bytes,
            kind: ContentKind::Pdf,
        }
    }

    async fn orphans(&self) -> i64 {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query_scalar("SELECT count(*) FROM upload_orphans")
            .fetch_one(&mut *tx)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_staged_upload_is_owned_by_its_orphan_row_until_the_sweep_is_due() {
    let fixture = fixture().await;
    let staged = upload::stage(
        &fixture.pool,
        &fixture.store,
        &fixture.upload(PDF),
        &clock(),
    )
    .await
    .unwrap();
    assert_eq!(fixture.orphans().await, 1);
    assert!(staged.object_key.belongs_to(fixture.org.as_uuid()));

    let early = now() + SignedDuration::from_mins(24 * 60 - 1);
    let retired = upload::sweep_orphans(&fixture.pool, &fixture.store, early).await;
    assert_eq!(retired.unwrap(), 0);
    fixture.store.head(&staged.object_key).await.unwrap();

    let due = now() + SignedDuration::from_hours(24);
    let retired = upload::sweep_orphans(&fixture.pool, &fixture.store, due).await;
    assert_eq!(retired.unwrap(), 1);
    assert_eq!(fixture.orphans().await, 0);
    assert!(matches!(
        fixture.store.head(&staged.object_key).await,
        Err(StorageError::NotFound)
    ));
}

#[tokio::test]
async fn a_refused_write_leaves_the_orphan_row_for_the_sweep() {
    let fixture = fixture().await;
    let result = upload::stage(
        &fixture.pool,
        &fixture.store,
        &fixture.upload(b"MZ not a resume"),
        &clock(),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(fixture.orphans().await, 1);
}

#[tokio::test]
async fn an_object_that_appears_late_is_gone_after_the_write_bound() {
    let fixture = fixture().await;
    let staged = upload::stage(
        &fixture.pool,
        &fixture.store,
        &fixture.upload(PDF),
        &clock(),
    )
    .await
    .unwrap();
    // The write failed as far as the server saw, and the object shows up two hours later.
    let key = &staged.object_key;
    fixture.store.delete_permanently(key).await.unwrap();
    let late = now() + SignedDuration::from_hours(2);
    let retired = upload::sweep_orphans(&fixture.pool, &fixture.store, late).await;
    assert_eq!(retired.unwrap(), 0);
    fixture.store.put(key, PDF, ContentKind::Pdf).await.unwrap();

    let due = now() + SignedDuration::from_hours(24);
    let retired = upload::sweep_orphans(&fixture.pool, &fixture.store, due).await;
    assert_eq!(retired.unwrap(), 1);
    assert!(matches!(
        fixture.store.head(key).await,
        Err(StorageError::NotFound)
    ));
}

#[tokio::test]
async fn a_write_that_would_start_late_is_not_started() {
    let fixture = fixture().await;
    let late = starting_after(SignedDuration::from_secs(5 * 60 + 1));
    let result = upload::stage(&fixture.pool, &fixture.store, &fixture.upload(PDF), &late).await;
    assert!(matches!(
        result,
        Err(UploadError::Storage(StorageError::Backend(_)))
    ));
    assert_eq!(fixture.orphans().await, 1);
    assert_eq!(std::fs::read_dir(fixture.root.path()).unwrap().count(), 0);

    let in_time = starting_after(SignedDuration::from_mins(5));
    upload::stage(
        &fixture.pool,
        &fixture.store,
        &fixture.upload(PDF),
        &in_time,
    )
    .await
    .unwrap();
}

fn settings() -> AdmissionSettings {
    AdmissionSettings {
        upload: Limits {
            total: 3,
            per_organization: 1,
        },
        erasure: Limits {
            total: 3,
            per_organization: 1,
        },
        reserve: 1,
    }
}

#[test]
fn an_organization_at_its_cap_leaves_room_for_the_others() {
    let admission = Admission::new(Limits {
        total: 3,
        per_organization: 1,
    });
    let first = OrganizationId::new();
    let held = admission.try_acquire(first).unwrap();
    assert!(admission.try_acquire(first).is_none());
    let others: Vec<_> = (0..2)
        .map(|_| admission.try_acquire(OrganizationId::new()).unwrap())
        .collect();
    assert!(admission.try_acquire(OrganizationId::new()).is_none());

    drop(held);
    assert!(admission.try_acquire(first).is_some());
    drop(others);
}

/// Sends a request that has to wait, and returns once it holds a waiting place.
async fn queued(
    admission: &Arc<Admission>,
    organization: OrganizationId,
) -> JoinHandle<Option<Permit>> {
    let before = admission.waiting();
    let shared = admission.clone();
    let request = tokio::spawn(async move { shared.acquire(organization, UPLOAD_WAIT).await });
    while admission.waiting() == before {
        assert!(!request.is_finished(), "the request did not wait");
        tokio::task::yield_now().await;
    }
    request
}

fn one_each(total: usize) -> Arc<Admission> {
    Arc::new(Admission::new(Limits {
        total,
        per_organization: 1,
    }))
}

#[tokio::test(start_paused = true)]
async fn a_wait_ends_after_five_seconds() {
    let admission = one_each(3);
    let organization = OrganizationId::new();
    let _held = admission.try_acquire(organization).unwrap();
    let started = Instant::now();

    let refused = admission.acquire(organization, UPLOAD_WAIT).await;

    assert!(refused.is_none());
    assert_eq!(started.elapsed(), Duration::from_secs(5));
    assert_eq!(admission.waiting(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_organization_with_a_full_queue_delays_no_other() {
    let admission = one_each(3);
    let busy = OrganizationId::new();
    let _held = admission.try_acquire(busy).unwrap();
    for _ in 0..WAITING_PLACES_PER_ORGANIZATION {
        queued(&admission, busy).await;
    }
    let started = Instant::now();

    let other = admission.acquire(OrganizationId::new(), UPLOAD_WAIT).await;

    assert!(other.is_some());
    assert_eq!(started.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_request_over_the_waiting_places_is_refused_at_once() {
    let admission = one_each(3);
    let organizations: Vec<_> = (0..3).map(|_| OrganizationId::new()).collect();
    let _held: Vec<_> = organizations
        .iter()
        .map(|&organization| admission.try_acquire(organization).unwrap())
        .collect();
    let started = Instant::now();
    for _ in 0..4 {
        queued(&admission, organizations[0]).await;
    }
    // The organization has no place left, although the replica has.
    let own = admission.acquire(organizations[0], UPLOAD_WAIT).await;
    for _ in 0..4 {
        queued(&admission, organizations[1]).await;
    }
    // The replica has no place left, although the organization has.
    let shared = admission.acquire(organizations[2], UPLOAD_WAIT).await;

    assert!(own.is_none() && shared.is_none());
    assert_eq!(started.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_dropped_request_frees_its_place_and_takes_no_permit() {
    let admission = one_each(3);
    let organization = OrganizationId::new();
    let held = admission.try_acquire(organization).unwrap();
    let gone = queued(&admission, organization).await;

    gone.abort();
    assert!(gone.await.is_err_and(|error| error.is_cancelled()));

    assert_eq!(admission.waiting(), 0);
    drop(held);
    assert!(admission.try_acquire(organization).is_some());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// The waiting places are never exceeded, a request is refused exactly when it can take
    /// neither a permit nor a place, and every request that waits is served in the end.
    #[test]
    fn places_stay_bounded_and_every_waiting_request_is_served(
        arrivals in prop::collection::vec(0_usize..4, 0..24),
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        runtime.block_on(async {
            let admission = one_each(3);
            let organizations: Vec<_> = (0..4).map(|_| OrganizationId::new()).collect();
            let (mut capped, mut waits) = ([false; 4], [0; 4]);
            let (mut held, mut waiting) = (Vec::new(), Vec::new());
            for n in arrivals {
                let organization = organizations[n];
                if !capped[n] && held.len() < 3 {
                    capped[n] = true;
                    held.push(admission.try_acquire(organization).expect("a free permit"));
                } else if waits[n] < WAITING_PLACES_PER_ORGANIZATION
                    && waiting.len() < WAITING_PLACES
                {
                    capped[n] = true;
                    waits[n] += 1;
                    let shared = admission.clone();
                    waiting.push(tokio::spawn(async move {
                        shared.acquire(organization, UPLOAD_WAIT).await.is_some()
                    }));
                    while admission.waiting() < waiting.len() {
                        tokio::task::yield_now().await;
                    }
                } else {
                    assert!(admission.acquire(organization, UPLOAD_WAIT).await.is_none());
                }
                assert_eq!(admission.waiting(), waiting.len());
            }
            drop(held);
            for request in waiting {
                assert!(request.await.unwrap(), "a waiting request got no permit");
            }
            assert_eq!(admission.waiting(), 0);
        });
    }
}

#[test]
fn startup_refuses_a_configuration_that_could_starve_the_pool() {
    assert_eq!(settings().validate(7), Ok(()));
    assert_eq!(
        settings().validate(6),
        Err(AdmissionConfigError::PoolTooSmall)
    );

    let mut zero = settings();
    zero.erasure.per_organization = 0;
    assert_eq!(zero.validate(7), Err(AdmissionConfigError::NotPositive));

    let mut no_reserve = settings();
    no_reserve.reserve = 0;
    assert_eq!(no_reserve.validate(7), Err(AdmissionConfigError::NoReserve));

    let mut greedy = settings();
    greedy.upload.per_organization = 2;
    assert_eq!(greedy.validate(7), Err(AdmissionConfigError::CapTooHigh));
}

/// Sends a staff upload that has to wait, and returns once it holds a waiting place.
async fn queued_staff(
    admission: &Arc<Admission>,
    organization: OrganizationId,
) -> JoinHandle<Option<Permit>> {
    let before = admission.waiting_staff();
    let shared = admission.clone();
    let request =
        tokio::spawn(async move { shared.acquire_staff(organization, UPLOAD_WAIT).await });
    while admission.waiting_staff() == before {
        assert!(!request.is_finished(), "the request did not wait");
        tokio::task::yield_now().await;
    }
    request
}

#[tokio::test(start_paused = true)]
async fn public_applications_leave_staff_their_own_places_in_one_line() {
    let admission = one_each(3);
    let organization = OrganizationId::new();
    let held = admission.try_acquire(organization).unwrap();
    let mut public = Vec::new();
    for _ in 0..WAITING_PLACES_PER_ORGANIZATION {
        public.push(queued(&admission, organization).await);
    }
    let staff = queued_staff(&admission, organization).await;
    let started = Instant::now();

    // An organization under its cap is not delayed by this queue.
    let other = admission
        .acquire_staff(OrganizationId::new(), UPLOAD_WAIT)
        .await;
    assert!(other.is_some());
    // First come, first served: the staff upload is behind the applications before it.
    drop(held);
    for application in public {
        let permit = application.await.unwrap();
        assert!(permit.is_some());
        assert!(!staff.is_finished(), "the staff upload overtook the line");
    }
    assert!(staff.await.unwrap().is_some());
    assert_eq!(started.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_staff_upload_over_its_places_is_refused_at_once_and_a_wait_ends() {
    let admission = one_each(3);
    let organizations: Vec<_> = (0..3).map(|_| OrganizationId::new()).collect();
    let _held: Vec<_> = organizations
        .iter()
        .map(|&organization| admission.try_acquire(organization).unwrap())
        .collect();
    let started = Instant::now();
    let mut waiting = Vec::new();
    for _ in 0..STAFF_WAITING_PLACES_PER_ORGANIZATION {
        waiting.push(queued_staff(&admission, organizations[0]).await);
    }
    let own = admission.acquire_staff(organizations[0], UPLOAD_WAIT).await;
    for _ in 0..STAFF_WAITING_PLACES_PER_ORGANIZATION {
        waiting.push(queued_staff(&admission, organizations[1]).await);
    }
    assert_eq!(admission.waiting_staff(), STAFF_WAITING_PLACES);
    let shared = admission.acquire_staff(organizations[2], UPLOAD_WAIT).await;

    assert!(own.is_none() && shared.is_none());
    assert_eq!(started.elapsed(), Duration::ZERO);
    for request in waiting {
        assert!(request.await.unwrap().is_none());
    }
    assert_eq!(started.elapsed(), UPLOAD_WAIT);
    assert_eq!(admission.waiting_staff(), 0);
}
