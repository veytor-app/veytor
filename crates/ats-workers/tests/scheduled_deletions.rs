//! Scheduled object deletions on a real PostgreSQL 17 queue and the versioned S3 test bucket
//! (offers and onboarding spec §7.17): `storage.enqueue_due_deletions` enqueues one
//! `storage.delete_due_objects` per organization with a due row, which deletes every version of
//! each due object and then its row, and never touches a row before its due time.

use std::sync::Arc;

use ats_core::ai::{ManualClock, SystemClock};
use ats_core::db;
use ats_core::ids::OrganizationId;
use ats_core::privacy::jobs::{
    self, DELETE_DUE_OBJECTS_JOB, DeleteDueObjects, DeleteDueObjectsJob, ENQUEUE_DUE_DELETIONS_JOB,
    EnqueueDueDeletions, EnqueueDueDeletionsJob,
};
use ats_core::repo::object_deletions::{self, DeletionReason, Due, DueClock, NewDeletion};
use ats_core::storage::{ContentKind, ObjectKey, ObjectStore, S3ObjectStore};
use ats_core::testing::erasure::pdf_with;
use ats_core::testing::s3::S3TestPrefix;
use ats_core::testing::{self, TestDatabase};
use ats_workers::{WorkerSettings, Workers};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

const T0: &str = "2026-03-02T09:00:00Z";

/// A transaction in system scope, as the sweeper's reads run.
async fn system(pool: &PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

struct World {
    _db: TestDatabase,
    pool: PgPool,
    prefix: S3TestPrefix,
    org: OrganizationId,
    store: Arc<dyn ObjectStore>,
    clock: Arc<ManualClock>,
    key: ObjectKey,
}

impl World {
    async fn new() -> Self {
        let db = TestDatabase::create().await;
        let pool = db::connect(&db.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let prefix = S3TestPrefix::new();
        let org = OrganizationId::from_uuid(prefix.organization_id());
        testing::create_organization_with_id(&pool, org, "scheduled-deletions").await;
        let store: Arc<dyn ObjectStore> = Arc::new(
            S3ObjectStore::new(prefix.settings(), 1024 * 1024, Arc::new(SystemClock)).unwrap(),
        );
        let key = prefix.key("documents", &Uuid::new_v4().to_string());
        Self {
            _db: db,
            pool,
            prefix,
            org,
            store,
            clock: Arc::new(ManualClock::new(T0.parse().unwrap())),
            key,
        }
    }

    fn due_clock(&self) -> DueClock {
        DueClock::Injected(self.clock.clone())
    }

    fn at(&self, minutes: i64) -> Timestamp {
        T0.parse::<Timestamp>().unwrap() + SignedDuration::from_mins(minutes)
    }

    /// Queues the world's key with `reason`, due `minutes` after T0, written at T0.
    async fn schedule(&self, reason: DeletionReason, minutes: i64) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        object_deletions::schedule(
            &mut tx,
            &NewDeletion {
                object_key: &self.key,
                reason,
                erasure_request_id: None,
                due: Due::At(self.at(minutes)),
            },
            self.at(0),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    /// The due times of the organization's rows, oldest first.
    async fn rows(&self) -> Vec<Timestamp> {
        let mut tx = system(&self.pool).await;
        let micros: Vec<i64> = sqlx::query_scalar(
            "SELECT (extract(epoch FROM due_at) * 1000000)::bigint FROM object_deletions
             WHERE organization_id = $1 ORDER BY due_at",
        )
        .bind(self.org.as_uuid())
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        micros
            .into_iter()
            .map(|at| Timestamp::from_microsecond(at).unwrap())
            .collect()
    }

    /// The versions and delete markers of the world's key in the bucket.
    async fn versions(&self) -> usize {
        self.prefix
            .versions()
            .await
            .iter()
            .filter(|(key, _)| key == self.key.as_str())
            .count()
    }

    async fn jobs(&self) -> (EnqueueDueDeletionsJob, DeleteDueObjectsJob) {
        let deletions = jobs::delete_due_objects_job(
            self.pool.clone(),
            Some(self.store.clone()),
            self.due_clock(),
        )
        .await
        .unwrap();
        let enqueue =
            jobs::enqueue_due_deletions_job(self.pool.clone(), deletions.clone(), self.due_clock())
                .await
                .unwrap();
        (enqueue, deletions)
    }

    /// Starts every worker on the world's clock and store, then stops them.
    async fn start_and_stop_workers(&self) {
        let workers = Workers::start_with(
            self.pool.clone(),
            WorkerSettings {
                clock: self.clock.clone(),
                storage: Some(self.store.clone()),
                deletions_due: self.due_clock(),
                ..WorkerSettings::new(testing::digest_keys())
            },
        )
        .await
        .unwrap();
        workers.shutdown().await.unwrap();
    }

    /// One scheduled run: the enqueuer's task, then every deletion task it enqueued. Returns the
    /// deletion tasks' inputs.
    async fn scheduled_run(&self) -> Vec<String> {
        let (enqueue, deletions) = self.jobs().await;
        enqueue.enqueue(&EnqueueDueDeletions {}).await.unwrap();
        assert!(
            enqueue
                .worker()
                .process_next_task()
                .await
                .unwrap()
                .is_some()
        );
        let inputs = pending_inputs(&self.pool).await;
        for _ in &inputs {
            assert!(
                deletions
                    .worker()
                    .process_next_task()
                    .await
                    .unwrap()
                    .is_some()
            );
        }
        inputs
    }
}

async fn pending_inputs(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT (input -> 'step_input')::text FROM underway.task
         WHERE task_queue_name = $1 AND state = 'pending'",
    )
    .bind(DELETE_DUE_OBJECTS_JOB)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn two_intents_of_one_key_delete_every_version_each_at_its_due_time_across_restarts() {
    let world = World::new().await;
    world
        .store
        .put(&world.key, &pdf_with("first"), ContentKind::Pdf)
        .await
        .unwrap();
    assert_eq!(world.prefix.put_raw(&world.key, b"second").await, 200);
    assert_eq!(world.versions().await, 2);
    world.schedule(DeletionReason::Superseded, 0).await;
    world.schedule(DeletionReason::Disposed, 30).await;
    // Repeating an intent keeps one row.
    world.schedule(DeletionReason::Disposed, 30).await;
    assert_eq!(world.rows().await, [world.at(0), world.at(30)]);

    // The workers stop before anything is due: both rows survive, and the object too.
    world.clock.set(world.at(-1));
    world.start_and_stop_workers().await;
    let schedule: (String, String) = sqlx::query_as(
        "SELECT schedule, timezone FROM underway.task_schedule WHERE task_queue_name = $1",
    )
    .bind(ENQUEUE_DUE_DELETIONS_JOB)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(schedule, ("0 */5 * * * *".to_owned(), "UTC".to_owned()));
    assert_eq!(world.rows().await, [world.at(0), world.at(30)]);
    assert_eq!(world.versions().await, 2);

    // Restarted at T0: the first intent deletes every version, and only its own row.
    world.clock.set(world.at(0));
    let expected = format!("{{\"organization_id\": \"{}\"}}", world.org);
    assert_eq!(world.scheduled_run().await, std::slice::from_ref(&expected));
    assert_eq!(world.versions().await, 0);
    assert_eq!(world.rows().await, [world.at(30)]);

    // Stopped and restarted again between the two due times; a new version is written.
    world.clock.set(world.at(1));
    world.start_and_stop_workers().await;
    assert_eq!(world.prefix.put_raw(&world.key, b"third").await, 200);
    assert_eq!(world.rows().await, [world.at(30)]);

    // A minute early, nothing is enqueued and nothing changes.
    world.clock.set(world.at(29));
    assert!(world.scheduled_run().await.is_empty());
    assert_eq!(world.versions().await, 1);
    assert_eq!(world.rows().await, [world.at(30)]);

    // At its due time, the second intent deletes the later version; no row remains.
    world.clock.set(world.at(30));
    assert_eq!(world.scheduled_run().await, [expected]);
    assert_eq!(world.versions().await, 0);
    assert!(world.rows().await.is_empty());
}

#[tokio::test]
async fn a_run_before_the_due_time_leaves_the_row_and_its_object_untouched() {
    let world = World::new().await;
    world
        .store
        .put(&world.key, &pdf_with("kept"), ContentKind::Pdf)
        .await
        .unwrap();
    world.schedule(DeletionReason::UploadReconcile, 10).await;
    let before = testing::snapshot(&world.pool, "object_deletions").await;
    world.clock.set(world.at(9));

    // Run directly for the organization, as a stale or repeated task would.
    let deleted = jobs::delete_due_objects(
        &world.pool,
        Some(world.store.as_ref()),
        &world.due_clock(),
        DeleteDueObjects {
            organization_id: world.org.as_uuid(),
        },
    )
    .await
    .unwrap();
    assert_eq!(deleted, 0);
    assert!(world.scheduled_run().await.is_empty());
    assert_eq!(
        testing::snapshot(&world.pool, "object_deletions").await,
        before
    );
    assert_eq!(world.versions().await, 1);
    assert_eq!(
        world.store.get(&world.key).await.unwrap().bytes,
        pdf_with("kept")
    );
}
