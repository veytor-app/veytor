//! Application lifecycle and lock ordering against PostgreSQL.

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{
    ApplicationId, BusinessUnitId, JobId, OrganizationId, PipelineStageId, UserId,
};
use ats_core::jobs::{self, JobStatus};
use ats_core::pipeline::{
    applications::{self, ApplicationError, Dispatch, Intake, Move, MoveItem},
    stages::{self, StageError},
};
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
    fixture: PipelineApplicationFixture,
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
        let (org, unit) = testing::create_organization(&pool, "pipeline-applications").await;
        let user =
            testing::insert_user(&pool, org, "owner@example.com", OrgRole::Owner, None).await;
        let candidate = testing::insert_candidate(
            &pool,
            org,
            unit,
            user,
            "Candidate",
            "first@example.com",
            before(),
        )
        .await;
        let fixture =
            testing::pipeline::insert_application(&pool, org, unit, candidate, user, before())
                .await;
        Self {
            pool,
            org,
            unit,
            user,
            fixture,
            _database: database,
        }
    }

    fn movement(&self, application: Uuid) -> Move {
        Move {
            job: None,
            to_stage: PipelineStageId::from_uuid(self.fixture.interview_stage_id),
            items: vec![MoveItem {
                application: ApplicationId::from_uuid(application),
                from_stage: PipelineStageId::from_uuid(self.fixture.applied_stage_id),
            }],
            moved_by: CreatedBy::User(self.user),
            trace_id: None,
            at: later(),
        }
    }

    fn job(&self) -> JobId {
        JobId::from_uuid(self.fixture.job_id)
    }
}

#[tokio::test]
async fn held_intake_stays_held_through_a_move_and_releases_once() {
    let world = World::new().await;
    jobs::testing::set_job_status(&world.pool, world.job(), JobStatus::Open, before()).await;
    let candidate = testing::insert_candidate(
        &world.pool,
        world.org,
        world.unit,
        world.user,
        "Held candidate",
        "held@example.com",
        before(),
    )
    .await;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let id = applications::create(
        &mut tx,
        world.unit,
        Intake {
            job: world.job(),
            candidate,
            created_by: CreatedBy::User(world.user),
            dispatch: Dispatch::Hold,
            trace_id: None,
            at: before(),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let card = repo::applications::get_card(&mut tx, world.unit, id.as_uuid())
        .await
        .unwrap()
        .unwrap();
    assert!(card.automations_held);
    let history = repo::applications::history(&mut tx, world.unit, world.job(), id.as_uuid())
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].from_stage_id, None);
    assert_eq!(history[0].to_stage_id, world.fixture.applied_stage_id);
    applications::move_stage(&mut tx, world.unit, world.movement(id.as_uuid()))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let card = repo::applications::get_card(&mut tx, world.unit, id.as_uuid())
        .await
        .unwrap()
        .unwrap();
    assert!(card.automations_held);
    assert_eq!(card.current_stage_id, world.fixture.interview_stage_id);
    let stored = repo::candidates::get(&mut tx, world.unit, candidate)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.last_activity_at, later());
    assert_eq!(
        stored.retention_until,
        ats_core::candidates::retention_until(later(), 365)
    );
    assert!(
        applications::release(&mut tx, world.unit, id, later())
            .await
            .unwrap()
    );
    assert!(
        !applications::release(&mut tx, world.unit, id, later())
            .await
            .unwrap()
    );
    assert!(
        !repo::applications::get_card(&mut tx, world.unit, id.as_uuid())
            .await
            .unwrap()
            .unwrap()
            .automations_held
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_failure_after_writes_rolls_back_the_move_history_and_activity() {
    let world = World::new().await;
    let app = world.fixture.application_id;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    applications::move_stage(&mut tx, world.unit, world.movement(app))
        .await
        .unwrap();
    let error = testing::try_execute(
        &mut tx,
        "SELECT 1 / (CASE WHEN $1::uuid = $2::uuid THEN 0 ELSE 1 END)",
        app,
        app,
    )
    .await
    .unwrap_err();
    assert!(error.starts_with("22012:"), "{error}");
    drop(tx);

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let card = repo::applications::get_card(&mut tx, world.unit, app)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(card.current_stage_id, world.fixture.applied_stage_id);
    let history = repo::applications::history(&mut tx, world.unit, world.job(), app)
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].id.as_uuid(), world.fixture.transition_id);
    let candidate = repo::candidates::get(&mut tx, world.unit, world.fixture.candidate_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(candidate.last_activity_at, before());
    assert_eq!(
        candidate.retention_until,
        ats_core::candidates::retention_until(before(), 365)
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn the_winner_of_the_archive_race_is_the_only_writer_that_commits() {
    for move_first in [true, false] {
        let world = World::new().await;
        let job = world.job();
        let target = world.fixture.interview_stage_id;
        let movement = world.movement(world.fixture.application_id);
        let mut first = testing::tenant_tx(&world.pool, world.org).await;
        let first_pid = testing::backend_pid(&mut first).await;
        let pool = world.pool.clone();
        let (org, unit) = (world.org, world.unit);
        if move_first {
            applications::move_stage(&mut first, unit, movement)
                .await
                .unwrap();
            let mut archive = tokio::spawn(async move {
                let mut tx = testing::tenant_tx(&pool, org).await;
                stages::archive(
                    &mut tx,
                    unit,
                    job,
                    PipelineStageId::from_uuid(target),
                    later(),
                )
                .await
                .map(|stage| stage.id)
            });
            testing::until_waiters_on_or_done(&world.pool, first_pid, 1, &mut archive).await;
            first.commit().await.unwrap();
            assert!(matches!(
                archive.await.unwrap(),
                Err(StageError::Conflict(_))
            ));
        } else {
            stages::archive(
                &mut first,
                unit,
                job,
                PipelineStageId::from_uuid(target),
                later(),
            )
            .await
            .unwrap();
            let mut movement = tokio::spawn(async move {
                let mut tx = testing::tenant_tx(&pool, org).await;
                applications::move_stage(&mut tx, unit, movement)
                    .await
                    .map(|moved| moved.applications)
            });
            testing::until_waiters_on_or_done(&world.pool, first_pid, 1, &mut movement).await;
            first.commit().await.unwrap();
            assert!(matches!(
                movement.await.unwrap(),
                Err(ApplicationError::ArchivedTarget)
            ));
        }
        let mut tx = testing::tenant_tx(&world.pool, world.org).await;
        let card = repo::applications::get_card(&mut tx, unit, world.fixture.application_id)
            .await
            .unwrap()
            .unwrap();
        let stages = repo::pipeline::list_stages(&mut tx, unit, job, true)
            .await
            .unwrap();
        let stage = stages.iter().find(|stage| stage.id == target).unwrap();
        assert_eq!(stage.archived_at.is_none(), move_first);
        assert_eq!(card.current_stage_id == target, move_first);
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn close_and_intake_order_on_the_same_job_lock() {
    use ats_core::jobs::workflow::{self, Context};
    for intake_first in [true, false] {
        let world = World::new().await;
        let job = world.job();
        let unit = world.unit;
        let org = world.org;
        jobs::testing::set_job_status(&world.pool, job, JobStatus::Open, before()).await;
        let candidate = testing::insert_candidate(
            &world.pool,
            org,
            unit,
            world.user,
            "Racing applicant",
            "race@example.com",
            before(),
        )
        .await;
        let context = Context {
            unit,
            by: CreatedBy::User(world.user),
            trace_id: None,
            now: later(),
        };
        let intake = Intake {
            job,
            candidate,
            created_by: context.by,
            dispatch: Dispatch::Enqueue,
            trace_id: None,
            at: later(),
        };
        let mut first = testing::tenant_tx(&world.pool, org).await;
        let pid = testing::backend_pid(&mut first).await;
        let pool = world.pool.clone();
        if intake_first {
            let application = applications::create(&mut first, unit, intake)
                .await
                .unwrap();
            let mut close = tokio::spawn(async move {
                let mut tx = testing::tenant_tx(&pool, org).await;
                workflow::close(&mut tx, &context, job).await.unwrap();
                tx.commit().await.unwrap();
            });
            testing::until_waiters_on_or_done(&world.pool, pid, 1, &mut close).await;
            first.commit().await.unwrap();
            close.await.unwrap();
            let mut tx = testing::tenant_tx(&world.pool, org).await;
            assert!(
                repo::applications::get_card(&mut tx, unit, application.as_uuid())
                    .await
                    .unwrap()
                    .is_some()
            );
        } else {
            workflow::close(&mut first, &context, job).await.unwrap();
            let mut create = tokio::spawn(async move {
                let mut tx = testing::tenant_tx(&pool, org).await;
                applications::create(&mut tx, unit, intake).await
            });
            testing::until_waiters_on_or_done(&world.pool, pid, 1, &mut create).await;
            first.commit().await.unwrap();
            assert!(matches!(
                create.await.unwrap(),
                Err(ApplicationError::JobState(JobStatus::Closed))
            ));
            let mut tx = testing::tenant_tx(&world.pool, org).await;
            assert!(
                repo::applications::for_candidate(&mut tx, unit, candidate)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
    }
}
