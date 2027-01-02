//! The multi-job bulk move of ADR 0021 A4 against PostgreSQL.

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{
    ApplicationId, BusinessUnitId, JobId, OrganizationId, PipelineStageId, UserId,
};
use ats_core::jobs::{self, JobStatus};
use ats_core::pipeline::applications::{ApplicationError, Dispatch, Intake};
use ats_core::pipeline::bulk::{self, BulkItem, BulkMove, BulkMoveRefusal};
use ats_core::privacy::audit::Actor;
use ats_core::repo::{self, candidates::CreatedBy};
use ats_core::testing::{self, TestDatabase, pipeline::PipelineApplicationFixture};
use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

struct World {
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
    /// One application in each of two jobs.
    jobs: [PipelineApplicationFixture; 2],
    queue: testing::pipeline::TestStageEntryQueue,
    _database: TestDatabase,
}

fn before() -> Timestamp {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

fn later() -> Timestamp {
    "2026-02-01T00:00:00Z".parse().unwrap()
}

impl World {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, unit) = testing::create_organization(&pool, "pipeline-bulk").await;
        let user =
            testing::insert_user(&pool, org, "owner@example.com", OrgRole::Owner, None).await;
        let mut jobs = Vec::new();
        for email in ["first@example.com", "second@example.com"] {
            let candidate =
                testing::insert_candidate(&pool, org, unit, user, "Candidate", email, before())
                    .await;
            jobs.push(
                testing::pipeline::insert_application(&pool, org, unit, candidate, user, before())
                    .await,
            );
        }
        let queue = testing::pipeline::stage_entry_queue(&pool).await;
        Self {
            pool,
            org,
            unit,
            user,
            jobs: jobs.try_into().unwrap(),
            queue,
            _database: database,
        }
    }

    fn movement_of(&self, job: usize) -> BulkItem {
        let fixture = &self.jobs[job];
        BulkItem {
            application: ApplicationId::from_uuid(fixture.application_id),
            from_stage: PipelineStageId::from_uuid(fixture.applied_stage_id),
            expected_revision: 0,
            to_stage: PipelineStageId::from_uuid(fixture.interview_stage_id),
        }
    }

    fn ids(&self) -> Vec<ApplicationId> {
        self.jobs
            .iter()
            .map(|job| ApplicationId::from_uuid(job.application_id))
            .collect()
    }

    fn movement(&self, items: Vec<BulkItem>) -> BulkMove {
        let moved_by = CreatedBy::User(self.user);
        BulkMove {
            items,
            moved_by: moved_by.into(),
            audit_actor: Actor::User(self.user),
            trace_id: None,
            at: later(),
        }
    }

    /// The stage of each of the two applications, as committed.
    async fn stages(&self) -> Vec<Uuid> {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let mut stages = Vec::new();
        for job in &self.jobs {
            let history = repo::applications::history(
                &mut tx,
                self.unit,
                JobId::from_uuid(job.job_id),
                job.application_id,
            )
            .await
            .unwrap();
            stages.push(history[0].to_stage_id);
        }
        stages
    }
}

#[tokio::test]
async fn applications_of_two_jobs_move_in_one_transaction_with_one_bulk_move_each() {
    let world = World::new().await;
    let items = vec![world.movement_of(0), world.movement_of(1)];
    let targets: Vec<_> = items.iter().map(|item| item.to_stage.as_uuid()).collect();

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let locked = bulk::lock(&mut tx, world.unit, &world.ids()).await.unwrap();
    let outcome = bulk::move_locked(&mut tx, locked, world.movement(items), &world.queue)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(outcome.bulk_move_ids.len(), 2);
    assert_ne!(outcome.bulk_move_ids[0], outcome.bulk_move_ids[1]);
    assert_eq!(world.stages().await, targets);
}

#[tokio::test]
async fn one_stale_item_refuses_every_job_and_names_it() {
    let world = World::new().await;
    let mut items = vec![world.movement_of(0), world.movement_of(1)];
    items[1].expected_revision = 7;
    let stale = items[1].application;

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let locked = bulk::lock(&mut tx, world.unit, &world.ids()).await.unwrap();
    let refusal = bulk::move_locked(&mut tx, locked, world.movement(items), &world.queue)
        .await
        .unwrap_err();
    let BulkMoveRefusal::Items(refused) = refusal else {
        panic!("expected refused items, got {refusal:?}");
    };
    assert_eq!(refused.stale.len(), 1);
    assert_eq!(refused.stale[0].application, stale);
    // Nothing was written before the refusal, so even a commit changes nothing.
    tx.commit().await.unwrap();
    assert_eq!(
        world.stages().await,
        world.jobs.each_ref().map(|job| job.applied_stage_id)
    );
}

#[tokio::test]
async fn a_lock_from_another_transaction_is_refused() {
    let world = World::new().await;
    let items = vec![world.movement_of(0)];
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let locked = bulk::lock(&mut tx, world.unit, &world.ids()).await.unwrap();
    tx.rollback().await.unwrap();

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let refusal = bulk::move_locked(&mut tx, locked, world.movement(items), &world.queue)
        .await
        .unwrap_err();
    assert!(matches!(
        refusal,
        BulkMoveRefusal::Move(ApplicationError::InvalidItems)
    ));
}

#[tokio::test]
async fn two_target_stages_for_one_job_are_refused_before_any_write() {
    let world = World::new().await;
    let fixture = &world.jobs[0];
    let candidate = testing::insert_candidate(
        &world.pool,
        world.org,
        world.unit,
        world.user,
        "Candidate",
        "third@example.com",
        before(),
    )
    .await;
    jobs::testing::set_job_status(
        &world.pool,
        JobId::from_uuid(fixture.job_id),
        JobStatus::Open,
        before(),
    )
    .await;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let second = ats_core::pipeline::applications::create(
        &mut tx,
        world.unit,
        Intake {
            job: JobId::from_uuid(fixture.job_id),
            candidate,
            created_by: CreatedBy::User(world.user),
            dispatch: Dispatch::Skip,
            source: "staff",
            referral_link: None,
            trace_id: None,
            at: before(),
        },
        &world.queue,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let first = world.movement_of(0);
    let other = BulkItem {
        application: second,
        from_stage: first.from_stage,
        expected_revision: 0,
        to_stage: PipelineStageId::from_uuid(world.jobs[1].interview_stage_id),
    };
    let ids = [first.application, second];
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let locked = bulk::lock(&mut tx, world.unit, &ids).await.unwrap();
    let refusal = bulk::move_locked(
        &mut tx,
        locked,
        world.movement(vec![first, other]),
        &world.queue,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        refusal,
        BulkMoveRefusal::Move(ApplicationError::InvalidItems)
    ));
}
