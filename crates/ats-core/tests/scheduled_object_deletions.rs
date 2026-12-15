//! Scheduled object deletions (offers and onboarding spec §7.17): the migration keeps every
//! existing outbox row as an erasure intent due when it was written, intents of one key coexist
//! by due time, a key of another organization is refused, an erasure's job reads only its due
//! rows, and a run deletes exactly the organization's due rows and their objects.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::Arc;

use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::db::{self, MIGRATOR};
use ats_core::ids::OrganizationId;
use ats_core::privacy::jobs::{self, DeleteDueObjects, DeleteObjects, PrivacyJobFailed};
use ats_core::privacy::sweep;
use ats_core::repo::object_deletions::{
    self, DeletionReason, Due, DueClock, NewDeletion, ScheduleError,
};
use ats_core::secret::Secret;
use ats_core::storage::{ContentKind, LocalFsObjectStore, ObjectKey, ObjectStore, StorageError};
use ats_core::testing::erasure::{FlakyStore, pdf_with};
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::Value;
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use uuid::Uuid;

/// The migration under test.
const SCHEDULED_DELETIONS: i64 = 20261213000000;
const T0: &str = "2026-03-02T09:00:00Z";

fn t0() -> Timestamp {
    T0.parse().unwrap()
}

fn minutes(n: i64) -> Timestamp {
    t0() + SignedDuration::from_mins(n)
}

/// A transaction in system scope, as the sweeper's reads run.
async fn system(pool: &PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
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

fn local_store(root: &std::path::Path) -> Arc<dyn ObjectStore> {
    Arc::new(LocalFsObjectStore::new(
        root.to_path_buf(),
        Secret::new(vec![7; 32]),
        1024 * 1024,
        Arc::new(ManualClock::new(t0())),
    ))
}

/// A completed erasure request of a new candidate, written with plain SQL so it works on any
/// schema since the outbox exists.
async fn erasure_request(pool: &PgPool, org: OrganizationId, slug: &str) -> Uuid {
    let unit = testing::create_business_unit(pool, org, slug).await;
    let owner = testing::insert_user(
        pool,
        org,
        &format!("owner@{slug}.example"),
        OrgRole::Owner,
        None,
    )
    .await;
    let candidate = testing::insert_candidate(
        pool,
        org,
        unit,
        owner,
        "Erased",
        &format!("erased@{slug}.example"),
        t0(),
    )
    .await;
    let id = Uuid::new_v4();
    let mut tx = system(pool).await;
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
    .bind(t0().as_microsecond())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

async fn rows(pool: &PgPool) -> Vec<Value> {
    testing::snapshot(pool, "object_deletions")
        .await
        .iter()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect()
}

async fn schedule(
    pool: &PgPool,
    org: OrganizationId,
    deletion: NewDeletion<'_>,
) -> Result<(), ScheduleError> {
    let mut tx = testing::tenant_tx(pool, org).await;
    let result = object_deletions::schedule(&mut tx, &deletion, t0()).await;
    if result.is_ok() {
        tx.commit().await.unwrap();
    }
    result
}

fn intent(key: &ObjectKey, reason: DeletionReason, due: Due) -> NewDeletion<'_> {
    NewDeletion {
        object_key: key,
        reason,
        erasure_request_id: None,
        due,
    }
}

/// Runs every migration before `version`.
async fn migrated_before(pool: &PgPool, version: i64) {
    let before = Migrator {
        migrations: Cow::Owned(
            MIGRATOR
                .iter()
                .filter(|migration| migration.version < version)
                .cloned()
                .collect(),
        ),
        ignore_missing: false,
        locking: true,
        no_tx: false,
    };
    before.run(pool).await.unwrap();
}

/// Writes a row with plain SQL in system scope, as a database before the migration under test
/// holds it.
async fn legacy_row(
    pool: &PgPool,
    org: OrganizationId,
    request: Option<Uuid>,
    object: &ObjectKey,
    due: Timestamp,
) -> u64 {
    let mut tx = system(pool).await;
    let result = sqlx::query(
        "INSERT INTO object_deletions (id, organization_id, erasure_request_id, object_key,
             reason, created_at, due_at)
         VALUES ($1, $2, $3, $4, $5, to_timestamp($6::float8 / 1e6),
             to_timestamp($6::float8 / 1e6))
         ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(org.as_uuid())
    .bind(request)
    .bind(object.as_str())
    .bind(if request.is_some() {
        "erasure"
    } else {
        "superseded"
    })
    .bind(due.as_microsecond())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    result.rows_affected()
}

/// Every row of `org`: its key, due time and erasure request, oldest first.
async fn intents_of(
    pool: &PgPool,
    org: OrganizationId,
) -> BTreeSet<(String, Timestamp, Option<Uuid>)> {
    let mut tx = system(pool).await;
    let rows: Vec<(String, i64, Option<Uuid>)> = sqlx::query_as(
        "SELECT object_key, (extract(epoch FROM due_at) * 1000000)::bigint, erasure_request_id
         FROM object_deletions WHERE organization_id = $1",
    )
    .bind(org.as_uuid())
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    rows.into_iter()
        .map(|(key, at, request)| (key, Timestamp::from_microsecond(at).unwrap(), request))
        .collect()
}

#[tokio::test]
async fn the_migration_keeps_existing_rows_as_erasure_intents_due_when_written() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    migrated_before(&pool, SCHEDULED_DELETIONS).await;
    let (org, _) = testing::create_organization(&pool, "before-migration").await;
    let request = erasure_request(&pool, org, "before-migration").await;
    let object = key(org);
    let mut tx = system(&pool).await;
    sqlx::query(
        "INSERT INTO object_deletions (id, organization_id, erasure_request_id, object_key,
             created_at)
         VALUES ($1, $2, $3, $4, to_timestamp($5::float8 / 1e6))",
    )
    .bind(Uuid::new_v4())
    .bind(org.as_uuid())
    .bind(request)
    .bind(object.as_str())
    .bind(minutes(-5).as_microsecond())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    db::migrate(&pool).await.unwrap();

    let rows = rows(&pool).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["reason"], "erasure");
    assert_eq!(row["due_at"], row["created_at"]);
    assert_eq!(row["erasure_request_id"], request.to_string());
    assert_eq!(row["object_key"], object.as_str());
}

#[tokio::test]
async fn intents_of_one_key_coexist_by_due_time_and_repeat_as_no_ops() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "intents").await;
    let (other, _) = testing::create_organization(&pool, "intents-other").await;
    let object = key(org);
    for due in [minutes(0), minutes(30), minutes(0), minutes(30)] {
        schedule(
            &pool,
            org,
            intent(&object, DeletionReason::Superseded, Due::At(due)),
        )
        .await
        .unwrap();
    }
    // Another reason for the same key and due time is the same intent.
    schedule(
        &pool,
        org,
        intent(&object, DeletionReason::Disposed, Due::At(minutes(30))),
    )
    .await
    .unwrap();
    let rows = rows(&pool).await;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["reason"] == "superseded"));
    assert!(rows.iter().all(|row| row["erasure_request_id"].is_null()));

    // A key of another organization is refused, and nothing is written.
    let foreign = key(other);
    assert!(matches!(
        schedule(
            &pool,
            org,
            intent(&foreign, DeletionReason::Disposed, Due::AtOnce)
        )
        .await,
        Err(ScheduleError::ForeignKey)
    ));
    // An erasure request that does not exist is refused by its foreign key.
    let unlinked = key(org);
    let mut linked = intent(&unlinked, DeletionReason::Erasure, Due::AtOnce);
    linked.erasure_request_id = Some(Uuid::new_v4());
    assert!(matches!(
        schedule(&pool, org, linked).await,
        Err(ScheduleError::Db(_))
    ));
    assert_eq!(testing::snapshot(&pool, "object_deletions").await.len(), 2);

    // Only the listed reasons exist.
    let mut tx = system(&pool).await;
    let invalid = sqlx::query(
        "INSERT INTO object_deletions (id, organization_id, object_key, reason, created_at,
             due_at)
         VALUES ($1, $2, $3, 'archived', now(), now())",
    )
    .bind(Uuid::new_v4())
    .bind(org.as_uuid())
    .bind(key(org).as_str())
    .execute(&mut *tx)
    .await;
    assert!(invalid.is_err());
    let reasons: BTreeSet<&str> = DeletionReason::ALL.iter().map(|r| r.as_str()).collect();
    assert_eq!(reasons.len(), 5);
}

#[tokio::test]
async fn the_upgrade_keeps_every_legacy_row_and_each_request_keeps_its_own() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    migrated_before(&pool, SCHEDULED_DELETIONS + 1).await;
    let (org, _) = testing::create_organization(&pool, "legacy-rows").await;
    let first = erasure_request(&pool, org, "legacy-first").await;
    let second = erasure_request(&pool, org, "legacy-second").await;
    let third = erasure_request(&pool, org, "legacy-third").await;
    let (shared, twice) = (key(org), key(org));
    // Two requests queued one object; one request queued another object at two due times; a
    // standalone intent deletes the shared object later.
    legacy_row(&pool, org, Some(first), &shared, minutes(0)).await;
    legacy_row(&pool, org, Some(second), &shared, minutes(1)).await;
    legacy_row(&pool, org, Some(first), &twice, minutes(2)).await;
    legacy_row(&pool, org, Some(first), &twice, minutes(3)).await;
    legacy_row(&pool, org, None, &shared, minutes(30)).await;
    assert_eq!(
        legacy_row(&pool, org, Some(third), &shared, minutes(0)).await,
        0
    );

    db::migrate(&pool).await.unwrap();

    let mut deletion = intent(&shared, DeletionReason::Erasure, Due::At(minutes(0)));
    deletion.erasure_request_id = Some(third);
    schedule(&pool, org, deletion).await.unwrap();

    let mut later = intent(&twice, DeletionReason::Erasure, Due::At(minutes(4)));
    later.erasure_request_id = Some(first);
    for _ in 0..2 {
        schedule(&pool, org, later.clone()).await.unwrap();
    }

    // Every intent keeps its key, due time, and request association.
    let shared_key = || shared.as_str().to_owned();
    let twice_key = || twice.as_str().to_owned();
    assert_eq!(
        intents_of(&pool, org).await,
        BTreeSet::from([
            (shared_key(), minutes(0), Some(first)),
            (shared_key(), minutes(0), Some(third)),
            (shared_key(), minutes(1), Some(second)),
            (twice_key(), minutes(2), Some(first)),
            (twice_key(), minutes(3), Some(first)),
            (twice_key(), minutes(4), Some(first)),
            (shared_key(), minutes(30), None),
        ])
    );
}

#[tokio::test]
async fn two_requests_keep_their_own_row_but_one_deletion_settles_the_deadline() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "two-requests").await;
    let first = erasure_request(&pool, org, "two-requests-first").await;
    let second = erasure_request(&pool, org, "two-requests-second").await;
    let shared = key(org);
    // Both erasures queue the object at once, in one sweep, so at one time; each repeats.
    for request in [first, second, first, second] {
        let mut deletion = intent(&shared, DeletionReason::Erasure, Due::AtOnce);
        deletion.erasure_request_id = Some(request);
        schedule(&pool, org, deletion).await.unwrap();
    }
    // A standalone intent of the same key and time is its own row, and repeats as a no-op.
    for _ in 0..2 {
        schedule(
            &pool,
            org,
            intent(&shared, DeletionReason::Superseded, Due::At(t0())),
        )
        .await
        .unwrap();
    }
    let shared_key = || shared.as_str().to_owned();
    assert_eq!(
        intents_of(&pool, org).await,
        BTreeSet::from([
            (shared_key(), t0(), Some(first)),
            (shared_key(), t0(), Some(second)),
            (shared_key(), t0(), None),
        ])
    );

    // The first job deletes the object once and settles every row of that key and deadline,
    // the second request's row and the standalone row included; the second job finds nothing.
    let root = tempfile::tempdir().unwrap();
    let store = local_store(root.path());
    for (request, deleted) in [(first, 1), (second, 0)] {
        let input = DeleteObjects {
            organization_id: org.as_uuid(),
            erasure_request_id: request,
        };
        assert_eq!(
            jobs::delete_objects(&pool, Some(store.as_ref()), input).await,
            Ok(deleted)
        );
    }
    assert_eq!(intents_of(&pool, org).await, BTreeSet::new());
}

#[tokio::test]
async fn an_erasure_job_deletes_only_its_due_rows() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "erasure-due").await;
    let request = erasure_request(&pool, org, "erasure-due").await;
    let root = tempfile::tempdir().unwrap();
    let store = local_store(root.path());
    let (now, later) = (key(org), key(org));
    for (object, due) in [(&now, Due::AtOnce), (&later, Due::At(Timestamp::MAX))] {
        store
            .put(object, &pdf_with("erased"), ContentKind::Pdf)
            .await
            .unwrap();
        let mut deletion = intent(object, DeletionReason::Erasure, due);
        deletion.erasure_request_id = Some(request);
        schedule(&pool, org, deletion).await.unwrap();
    }

    let input = DeleteObjects {
        organization_id: org.as_uuid(),
        erasure_request_id: request,
    };
    assert_eq!(
        jobs::delete_objects(&pool, Some(store.as_ref()), input).await,
        Ok(1)
    );
    assert!(matches!(store.get(&now).await, Err(StorageError::NotFound)));
    assert!(store.get(&later).await.is_ok());
    let rows = rows(&pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["object_key"], later.as_str());
}

#[tokio::test]
async fn due_rows_without_a_store_fail_and_wait() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "no-store").await;
    let object = key(org);
    schedule(
        &pool,
        org,
        intent(&object, DeletionReason::UploadRejected, Due::At(minutes(0))),
    )
    .await
    .unwrap();
    let input = DeleteDueObjects {
        organization_id: org.as_uuid(),
    };
    let early = DueClock::Injected(Arc::new(ManualClock::new(minutes(-1))));
    assert_eq!(
        jobs::delete_due_objects(&pool, None, &early, input).await,
        Ok(0)
    );
    let due = DueClock::Injected(Arc::new(ManualClock::new(minutes(0))));
    assert_eq!(
        jobs::delete_due_objects(&pool, None, &due, input).await,
        Err(PrivacyJobFailed::DueStorageNotConfigured)
    );
    assert_eq!(rows(&pool).await.len(), 1);
}

#[tokio::test]
async fn an_undeletable_object_never_stops_the_later_due_rows() {
    let (_db, pool) = migrated().await;
    let (org, _) = testing::create_organization(&pool, "stuck-row").await;
    let root = tempfile::tempdir().unwrap();
    let store = FlakyStore::new(local_store(root.path()));
    let (stuck, later) = (key(org), key(org));
    for (object, due) in [(&stuck, minutes(0)), (&later, minutes(1))] {
        store
            .put(object, &pdf_with("scheduled"), ContentKind::Pdf)
            .await
            .unwrap();
        schedule(
            &pool,
            org,
            intent(object, DeletionReason::Superseded, Due::At(due)),
        )
        .await
        .unwrap();
    }
    let input = DeleteDueObjects {
        organization_id: org.as_uuid(),
    };
    store.fail_deletes_of(Some(stuck.clone()));
    let clock = Arc::new(ManualClock::new(minutes(2)));
    let due = DueClock::Injected(clock.clone());

    // The oldest row fails; the later one is still deleted in the same run, and the job fails.
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(&store), &due, input).await,
        Err(PrivacyJobFailed::DueObjectStore)
    );
    assert!(matches!(
        store.get(&later).await,
        Err(StorageError::NotFound)
    ));
    assert!(store.get(&stuck).await.is_ok());
    assert_eq!(
        rows_of(&pool, org).await,
        vec![(stuck.as_str().to_owned(), minutes(0))]
    );
    let row = &rows(&pool).await[0];
    assert_eq!(row["attempts"], 1);
    assert!(!row["next_attempt_at"].is_null());

    // Until its next attempt the failed row is not read again, so a retry has nothing to do.
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(&store), &due, input).await,
        Ok(0)
    );
    assert_eq!(rows(&pool).await[0]["attempts"], 1);
    assert!(
        sweep::organizations_with_due_deletions(&pool, &due)
            .await
            .unwrap()
            .is_empty()
    );

    // Once the store is healthy and the next attempt is due, a later run deletes it.
    store.fail_deletes_of(None);
    clock.set(minutes(2 * 60 + 2));
    assert_eq!(
        sweep::organizations_with_due_deletions(&pool, &due)
            .await
            .unwrap(),
        vec![org]
    );
    assert_eq!(
        jobs::delete_due_objects(&pool, Some(&store), &due, input).await,
        Ok(1)
    );
    assert!(matches!(
        store.get(&stuck).await,
        Err(StorageError::NotFound)
    ));
    assert!(rows(&pool).await.is_empty());
}

/// One intent of a case: which of the case's keys, its due time in minutes after T0, and its
/// reason.
type Plan = (usize, i64, usize);

const KEYS: usize = 3;

fn plans() -> impl Strategy<Value = (Vec<Plan>, i64)> {
    (
        prop::collection::vec((0..KEYS, -30i64..=30, 0..DeletionReason::ALL.len()), 1..8),
        -30i64..=30,
    )
}

#[test]
fn a_run_deletes_exactly_the_due_rows_and_their_objects() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (_db, pool) = runtime.block_on(migrated());
    let root = tempfile::tempdir().unwrap();
    let store = local_store(root.path());
    let mut runner = TestRunner::new(Config {
        cases: 16,
        failure_persistence: None,
        ..Config::default()
    });
    let case = std::sync::atomic::AtomicUsize::new(0);
    runner
        .run(&plans(), |(plans, at)| {
            let case = case.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            runtime.block_on(run_case(&pool, store.as_ref(), &plans, at, case))
        })
        .unwrap();
}

async fn run_case(
    pool: &PgPool,
    store: &dyn ObjectStore,
    plans: &[Plan],
    at: i64,
    case: usize,
) -> Result<(), TestCaseError> {
    let (org, _) = testing::create_organization(pool, &format!("due-case-{case}")).await;
    let (neighbour, _) = testing::create_organization(pool, &format!("due-next-{case}")).await;
    let keys: Vec<ObjectKey> = (0..KEYS).map(|_| key(org)).collect();
    let neighbour_key = key(neighbour);
    for object in keys.iter().chain([&neighbour_key]) {
        store
            .put(object, &pdf_with("scheduled"), ContentKind::Pdf)
            .await
            .unwrap();
    }
    for &(index, due, reason) in plans {
        schedule(
            pool,
            org,
            intent(
                &keys[index],
                DeletionReason::ALL[reason],
                Due::At(minutes(due)),
            ),
        )
        .await
        .unwrap();
    }
    // The neighbour's intent is due too; a run for `org` never touches it.
    schedule(
        pool,
        neighbour,
        intent(
            &neighbour_key,
            DeletionReason::Disposed,
            Due::At(minutes(-60)),
        ),
    )
    .await
    .unwrap();
    let neighbour_before = rows_of(pool, neighbour).await;

    let intents: BTreeSet<(usize, i64)> = plans.iter().map(|&(k, due, _)| (k, due)).collect();
    let clock = DueClock::Injected(Arc::new(ManualClock::new(minutes(at))));
    let deleted = jobs::delete_due_objects(
        pool,
        Some(store),
        &clock,
        DeleteDueObjects {
            organization_id: org.as_uuid(),
        },
    )
    .await
    .unwrap();

    let due: BTreeSet<(usize, i64)> = intents.iter().copied().filter(|&(_, d)| d <= at).collect();
    prop_assert_eq!(deleted, due.len() as u64);
    let expected: BTreeSet<(String, Timestamp)> = intents
        .iter()
        .filter(|&&(_, d)| d > at)
        .map(|&(k, d)| (keys[k].as_str().to_owned(), minutes(d)))
        .collect();
    let remaining: BTreeSet<(String, Timestamp)> = rows_of(pool, org).await.into_iter().collect();
    prop_assert_eq!(remaining, expected);
    for (index, object) in keys.iter().enumerate() {
        let gone = due.iter().any(|&(k, _)| k == index);
        prop_assert_eq!(
            matches!(store.get(object).await, Err(StorageError::NotFound)),
            gone
        );
    }
    prop_assert!(store.get(&neighbour_key).await.is_ok());
    prop_assert_eq!(rows_of(pool, neighbour).await, neighbour_before);
    Ok(())
}

async fn rows_of(pool: &PgPool, org: OrganizationId) -> Vec<(String, Timestamp)> {
    let mut tx = system(pool).await;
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
