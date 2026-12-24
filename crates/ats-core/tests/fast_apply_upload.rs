//! The upload step of a public application (career-site-and-fast-apply §§5.11, 7.6).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ats_core::ai::{BoxFuture, Clock, ManualClock, SystemClock};
use ats_core::db;
use ats_core::fast_apply::upload::{
    self, Admission, AdmissionConfigError, AdmissionSettings, Limits, Upload, UploadError,
};
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::secret::Secret;
use ats_core::storage::{ContentKind, LocalFsObjectStore, ObjectStore, StorageError};
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;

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
