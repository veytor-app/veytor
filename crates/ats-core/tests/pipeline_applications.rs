//! Application lifecycle and lock ordering against PostgreSQL.

use ats_core::auth::OrgRole;
use ats_core::candidates::identity::ProofKind;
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
        let queue = testing::pipeline::stage_entry_queue(&pool).await;
        Self {
            pool,
            org,
            unit,
            user,
            fixture,
            queue,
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
                expected_revision: 0,
            }],
            moved_by: CreatedBy::User(self.user).into(),
            trace_id: None,
            at: later(),
            candidate_message_provenance: None,
        }
    }

    async fn configure(&self, stage: Uuid, automations: Vec<stages::Automation>) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        stages::update(
            &mut tx,
            self.unit,
            self.job(),
            PipelineStageId::from_uuid(stage),
            stages::StagePatch {
                name: None,
                after_stage_id: None,
                entry_automations: Some(automations),
                expected_entry_automations: None,
            },
            before(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn runs(&self, application: Uuid) -> Vec<repo::stage_automation_runs::RunSummary> {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        repo::stage_automation_runs::summaries(&mut tx, self.unit, application)
            .await
            .unwrap()
    }

    async fn queue_count(&self) -> usize {
        testing::pipeline::queued_stage_entry_jobs(&self.pool)
            .await
            .len()
    }

    async fn move_application(&self) -> ats_core::pipeline::automations::StageEntryInput {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        applications::move_stage(
            &mut tx,
            self.unit,
            self.movement(self.fixture.application_id),
            &self.queue,
        )
        .await
        .unwrap();
        let transition = repo::applications::history(
            &mut tx,
            self.unit,
            self.job(),
            self.fixture.application_id,
        )
        .await
        .unwrap()[0]
            .id;
        tx.commit().await.unwrap();
        ats_core::pipeline::automations::StageEntryInput {
            organization_id: self.org.as_uuid(),
            transition_id: transition.as_uuid(),
        }
    }

    async fn deliver(
        &self,
        sender: &dyn ats_core::email::EmailSender,
        input: ats_core::pipeline::automations::StageEntryInput,
    ) -> Result<(), ats_core::pipeline::automations::DeliveryError> {
        self.deliver_with_hook(sender, input, async || {}).await
    }

    async fn deliver_with_hook(
        &self,
        sender: &dyn ats_core::email::EmailSender,
        input: ats_core::pipeline::automations::StageEntryInput,
        hook: impl AsyncFn(),
    ) -> Result<(), ats_core::pipeline::automations::DeliveryError> {
        let clock = ats_core::ai::ManualClock::new(later());
        let delivery = ats_core::pipeline::automations::Delivery {
            assessments: None,
            keys: &ats_core::testing::digest_keys(),
            sender: Some(sender),
            clock: &clock,
            public_origin: Some("https://ats.example.test"),
            lock_timeout: std::time::Duration::from_secs(1),
            send_deadline: std::time::Duration::from_secs(5),
            monotonic: &std::time::Instant::now,
        };
        ats_core::pipeline::automations::run_transition_with_hook(
            &self.pool, &delivery, input, hook,
        )
        .await
    }

    fn job(&self) -> JobId {
        JobId::from_uuid(self.fixture.job_id)
    }
}

#[tokio::test]
async fn held_intake_stays_held_through_a_move_and_releases_once() {
    let world = World::new().await;
    jobs::testing::set_job_status(&world.pool, world.job(), JobStatus::Open, before()).await;
    world
        .configure(world.fixture.applied_stage_id, vec![candidate_email()])
        .await;
    world
        .configure(
            world.fixture.interview_stage_id,
            vec![candidate_email(), notification(vec![world.user])],
        )
        .await;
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
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let card = repo::applications::get_card(&mut tx, world.unit, id.as_uuid())
        .await
        .unwrap()
        .unwrap();
    assert!(card.automations_held);
    assert_eq!(world.queue_count().await, 0);
    let history = repo::applications::history(&mut tx, world.unit, world.job(), id.as_uuid())
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].from_stage_id, None);
    assert_eq!(history[0].to_stage_id, world.fixture.applied_stage_id);
    applications::move_stage(
        &mut tx,
        world.unit,
        world.movement(id.as_uuid()),
        &world.queue,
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
    assert_eq!(world.queue_count().await, 0);
    assert!(world.runs(id.as_uuid()).await.is_empty());
    assert_eq!(card.current_stage_id, world.fixture.interview_stage_id);
    let transition = repo::applications::history(&mut tx, world.unit, world.job(), id.as_uuid())
        .await
        .unwrap()[0]
        .id;
    tx.commit().await.unwrap();
    let sender = ats_core::email::RecordingEmailSender::new();
    world
        .deliver(
            &sender,
            ats_core::pipeline::automations::StageEntryInput {
                organization_id: world.org.as_uuid(),
                transition_id: transition.as_uuid(),
            },
        )
        .await
        .unwrap();
    let clock = ats_core::ai::ManualClock::new(later());
    clock.advance(std::time::Duration::from_secs(15 * 60));
    ats_core::pipeline::automations::recover(
        &world.pool,
        &clock,
        &world.queue,
        std::time::Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert!(sender.sent().is_empty());
    assert_eq!(world.queue_count().await, 0);
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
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
        applications::release(&mut tx, world.unit, id, later(), &world.queue)
            .await
            .unwrap()
    );
    assert!(
        !applications::release(&mut tx, world.unit, id, later(), &world.queue)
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
    assert_eq!(world.queue_count().await, 0);
    assert!(world.runs(id.as_uuid()).await.is_empty());
}

#[tokio::test]
async fn a_failure_after_writes_rolls_back_the_move_history_and_activity() {
    let world = World::new().await;
    let app = world.fixture.application_id;
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    applications::move_stage(&mut tx, world.unit, world.movement(app), &world.queue)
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
    use ats_core::pipeline::events::{EventKind, Position, replay};
    let rows = replay(
        &world.pool,
        world.org,
        world.job(),
        Position::at_horizon(0),
        Position::at_horizon(i64::MAX),
        100,
    )
    .await
    .unwrap();
    assert!(
        rows.events
            .iter()
            .all(|event| event.kind != EventKind::ApplicationsMoved)
    );
    assert_eq!(world.queue_count().await, 0);
    assert!(world.runs(app).await.is_empty());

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
            applications::move_stage(&mut first, unit, movement, &world.queue)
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
            let queue = world.queue.clone();
            let mut movement = tokio::spawn(async move {
                let mut tx = testing::tenant_tx(&pool, org).await;
                applications::move_stage(&mut tx, unit, movement, &queue)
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
            confirmed: None,
            indexing: Default::default(),
        };
        let intake = Intake {
            job,
            candidate,
            created_by: context.by,
            dispatch: Dispatch::Enqueue,
            source: "staff",
            referral_link: None,
            trace_id: None,
            at: later(),
        };
        let mut first = testing::tenant_tx(&world.pool, org).await;
        let pid = testing::backend_pid(&mut first).await;
        let pool = world.pool.clone();
        if intake_first {
            let application = applications::create(&mut first, unit, intake, &world.queue)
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
            let queue = world.queue.clone();
            let mut create = tokio::spawn(async move {
                let mut tx = testing::tenant_tx(&pool, org).await;
                applications::create(&mut tx, unit, intake, &queue).await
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

#[tokio::test]
async fn stage_entry_queue_commits_with_the_move() {
    let world = World::new().await;
    let target = PipelineStageId::from_uuid(world.fixture.interview_stage_id);
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    stages::update(
        &mut tx,
        world.unit,
        world.job(),
        target,
        stages::StagePatch {
            name: None,
            after_stage_id: None,
            entry_automations: Some(vec![stages::Automation::SendCandidateEmail {
                id: Uuid::new_v4(),
                subject: "Interview invitation".into(),
                body: "Hello {{candidate_name}}".into(),
            }]),
            expected_entry_automations: None,
        },
        before(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    applications::move_stage(
        &mut tx,
        world.unit,
        world.movement(world.fixture.application_id),
        &world.queue,
    )
    .await
    .unwrap();

    // The queue entry must be invisible outside the application transaction.
    let count = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM underway.task WHERE task_queue_name = 'pipeline.stage_entry'",
        )
        .fetch_one(&world.pool)
    };
    assert_eq!(count().await.unwrap(), 0);
    tx.commit().await.unwrap();
    assert_eq!(count().await.unwrap(), 1);
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let transition = repo::applications::history(
        &mut tx,
        world.unit,
        world.job(),
        world.fixture.application_id,
    )
    .await
    .unwrap()[0]
        .id;
    tx.commit().await.unwrap();
    let sender = ats_core::email::RecordingEmailSender::new();
    let clock = ats_core::ai::ManualClock::new(later());
    let input = ats_core::pipeline::automations::StageEntryInput {
        organization_id: world.org.as_uuid(),
        transition_id: transition.as_uuid(),
    };
    let delivery = ats_core::pipeline::automations::Delivery {
        assessments: None,
        keys: &ats_core::testing::digest_keys(),
        sender: Some(&sender),
        clock: &clock,
        public_origin: Some("https://ats.example.test"),
        lock_timeout: std::time::Duration::from_secs(2),
        send_deadline: std::time::Duration::from_secs(5),
        monotonic: &std::time::Instant::now,
    };
    ats_core::pipeline::automations::run_transition(&world.pool, &delivery, input)
        .await
        .unwrap();
    ats_core::pipeline::automations::run_transition(&world.pool, &delivery, input)
        .await
        .unwrap();
    let messages = sender.sent();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].email.subject(), "Interview invitation");
    assert_eq!(messages[0].email.text_body(), "Hello Candidate");
}

fn candidate_email() -> stages::Automation {
    stages::Automation::SendCandidateEmail {
        id: Uuid::new_v4(),
        subject: "Welcome {{candidate_name}}".to_owned(),
        body: "Thank you for applying to {{job_title}} at {{company_name}}.".to_owned(),
    }
}

fn notification(users: Vec<UserId>) -> stages::Automation {
    stages::Automation::NotifyUsers {
        id: Uuid::new_v4(),
        user_ids: users.into_iter().map(UserId::as_uuid).collect(),
        message: None,
    }
}

#[tokio::test]
async fn a_held_intake_released_in_its_first_stage_enqueues_once() {
    let world = World::new().await;
    jobs::testing::set_job_status(&world.pool, world.job(), JobStatus::Open, before()).await;
    world
        .configure(world.fixture.applied_stage_id, vec![candidate_email()])
        .await;
    let candidate = testing::insert_candidate(
        &world.pool,
        world.org,
        world.unit,
        world.user,
        "Held candidate",
        "held@example.test",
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
    assert_eq!(world.queue_count().await, 0);
    assert!(world.runs(id.as_uuid()).await.is_empty());
    for expected in [true, false] {
        let mut tx = testing::tenant_tx(&world.pool, world.org).await;
        assert_eq!(
            applications::release(&mut tx, world.unit, id, later(), &world.queue)
                .await
                .unwrap(),
            expected
        );
        tx.commit().await.unwrap();
        assert_eq!(world.queue_count().await, 1);
        assert_eq!(world.runs(id.as_uuid()).await.len(), 1);
    }
}

#[tokio::test]
async fn stage_left_and_foreign_transition_send_nothing() {
    let world = World::new().await;
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    let sender = ats_core::email::RecordingEmailSender::new();
    let (other, _) = testing::create_organization(&world.pool, "other-automation").await;
    world
        .deliver(
            &sender,
            ats_core::pipeline::automations::StageEntryInput {
                organization_id: other.as_uuid(),
                ..input
            },
        )
        .await
        .unwrap();
    assert!(sender.sent().is_empty());
    assert_eq!(
        world.runs(world.fixture.application_id).await[0].status,
        "pending"
    );

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let mut movement = world.movement(world.fixture.application_id);
    movement.to_stage = PipelineStageId::from_uuid(world.fixture.applied_stage_id);
    movement.items[0].from_stage = PipelineStageId::from_uuid(world.fixture.interview_stage_id);
    movement.items[0].expected_revision = 1;
    applications::move_stage(&mut tx, world.unit, movement, &world.queue)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    world.deliver(&sender, input).await.unwrap();
    assert!(sender.sent().is_empty());
    let runs = world.runs(world.fixture.application_id).await;
    assert_eq!(runs[0].status, "skipped");
    assert_eq!(runs[0].outcome_code.as_deref(), Some("stage_left"));
}

struct FailingRecipient {
    sender: ats_core::email::RecordingEmailSender,
    address: &'static str,
}

impl ats_core::email::EmailSender for FailingRecipient {
    fn send(
        &self,
        email: ats_core::email::OutboundEmail,
    ) -> ats_core::email::BoxFuture<
        '_,
        Result<ats_core::email::SentEmail, ats_core::email::EmailError>,
    > {
        Box::pin(async move {
            if email.to()[0].address() == self.address {
                return Err(ats_core::email::EmailError::Unavailable);
            }
            self.sender.send(email).await
        })
    }
}

#[tokio::test]
async fn a_failed_recipient_does_not_repeat_another_recipients_email() {
    let world = World::new().await;
    let other = testing::insert_user(
        &world.pool,
        world.org,
        "second@example.test",
        OrgRole::Owner,
        None,
    )
    .await;
    world
        .configure(
            world.fixture.interview_stage_id,
            vec![notification(vec![world.user, other])],
        )
        .await;
    let input = world.move_application().await;
    let sender = FailingRecipient {
        sender: ats_core::email::RecordingEmailSender::new(),
        address: "second@example.test",
    };
    for attempt in 1..=5 {
        assert_eq!(world.deliver(&sender, input).await.is_ok(), attempt == 5);
        assert_eq!(sender.sender.sent().len(), 1);
    }
    let runs = world.runs(world.fixture.application_id).await;
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().any(|run| run.status == "failed" && run.outcome_code.as_deref() == Some("send_failed")));
    let sent = runs.iter().find(|run| run.status == "sent").unwrap();
    assert_eq!(
        sender.sender.sent()[0].email.idempotency_key().as_str(),
        sent.id.to_string()
    );
    world.deliver(&sender, input).await.unwrap();
    assert_eq!(sender.sender.sent().len(), 1);
}

#[tokio::test]
async fn revoking_recipient_access_leaves_other_runs_deliverable() {
    for masked in [false, true] {
        let world = World::new().await;
        let other = testing::insert_user(
            &world.pool,
            world.org,
            "second@example.test",
            OrgRole::Member,
            None,
        )
        .await;
        testing::insert_membership(
            &world.pool,
            world.org,
            other,
            world.unit,
            ats_core::auth::permissions::BusinessUnitRole::Recruiter,
        )
        .await;
        world
            .configure(
                world.fixture.interview_stage_id,
                vec![notification(vec![world.user, other])],
            )
            .await;
        let input = world.move_application().await;
        if masked {
            testing::set_business_unit_state(&world.pool, world.unit, false, true).await;
            let mut tx = testing::tenant_tx(&world.pool, world.org).await;
            repo::memberships::replace_for_user(
                &mut tx,
                other,
                &std::collections::BTreeMap::from([(
                    world.unit,
                    ats_core::auth::permissions::BusinessUnitRole::ClientReviewer,
                )]),
                later(),
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        } else {
            testing::set_user_status(&world.pool, other, ats_core::auth::UserStatus::Deactivated)
                .await;
        }
        let sender = ats_core::email::RecordingEmailSender::new();
        world.deliver(&sender, input).await.unwrap();
        assert_eq!(sender.sent().len(), 1);
        assert_eq!(
            sender.sent()[0].email.to()[0].address(),
            "owner@example.com"
        );
        // The task ran, as its worker would record it.
        testing::system_execute(
            &world.pool,
            "DELETE FROM underway.task WHERE task_queue_name = 'pipeline.stage_entry'",
        )
        .await;
        assert!(
            world
                .runs(world.fixture.application_id)
                .await
                .iter()
                .any(|run| run.outcome_code.as_deref() == Some("no_recipient"))
        );
    }
}

#[tokio::test]
async fn notification_claim_and_admin_demotion_are_ordered() {
    use std::sync::Arc;

    for demotion_first in [true, false] {
        let world = Arc::new(World::new().await);
        let admin = testing::insert_user(
            &world.pool,
            world.org,
            "admin@example.test",
            OrgRole::Admin,
            None,
        )
        .await;
        world
            .configure(
                world.fixture.interview_stage_id,
                vec![notification(vec![admin])],
            )
            .await;
        let input = world.move_application().await;
        let sender = Arc::new(ats_core::email::RecordingEmailSender::new());
        let mut barrier = world.pool.begin().await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *barrier)
            .await
            .unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(world.org.to_string())
            .execute(&mut *barrier)
            .await
            .unwrap();
        if demotion_first {
            sqlx::query("SELECT id FROM organizations WHERE id = $1 FOR NO KEY UPDATE")
                .bind(world.org.as_uuid())
                .execute(&mut *barrier)
                .await
                .unwrap();
            sqlx::query(
                "UPDATE users SET org_role = 'member' WHERE organization_id = $1 AND id = $2",
            )
            .bind(world.org.as_uuid())
            .bind(admin.as_uuid())
            .execute(&mut *barrier)
            .await
            .unwrap();
        } else {
            // The worker has read the user before reaching the membership query.
            sqlx::query("LOCK TABLE business_unit_memberships IN ACCESS EXCLUSIVE MODE")
                .execute(&mut *barrier)
                .await
                .unwrap();
        }
        let mut delivery = tokio::spawn({
            let world = world.clone();
            let sender = sender.clone();
            async move { world.deliver(sender.as_ref(), input).await }
        });
        testing::until_waiters_on_or_done(&world.pool, pid, 1, &mut delivery).await;
        if demotion_first {
            barrier.commit().await.unwrap();
            delivery.await.unwrap().unwrap();
            assert!(sender.sent().is_empty());
            assert_eq!(
                world.runs(world.fixture.application_id).await[0]
                    .outcome_code
                    .as_deref(),
                Some("no_recipient")
            );
        } else {
            let mut demotion = tokio::spawn({
                let world = world.clone();
                async move {
                    let mut tx = world.pool.begin().await.unwrap();
                    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
                        .bind(world.org.to_string())
                        .execute(&mut *tx)
                        .await
                        .unwrap();
                    sqlx::query("SELECT id FROM organizations WHERE id = $1 FOR NO KEY UPDATE")
                        .bind(world.org.as_uuid())
                        .execute(&mut *tx)
                        .await
                        .unwrap();
                    sqlx::query("UPDATE users SET org_role = 'member' WHERE organization_id = $1 AND id = $2")
                        .bind(world.org.as_uuid()).bind(admin.as_uuid()).execute(&mut *tx).await.unwrap();
                    tx.commit().await.unwrap();
                }
            });
            testing::until_waiters_on_or_done(&world.pool, pid, 2, &mut demotion).await;
            barrier.commit().await.unwrap();
            delivery.await.unwrap().unwrap();
            demotion.await.unwrap();
            assert_eq!(sender.sent().len(), 1);
        }
    }
}

#[tokio::test]
async fn transient_failure_is_retried_with_the_same_run_key() {
    let world = World::new().await;
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    let sender = ats_core::email::RecordingEmailSender::new();
    sender.fail_next(ats_core::email::EmailError::Unavailable);
    assert!(world.deliver(&sender, input).await.is_err());
    assert_eq!(
        world.runs(world.fixture.application_id).await[0].status,
        "pending"
    );
    world.deliver(&sender, input).await.unwrap();
    assert_eq!(sender.sent().len(), 1);
    let runs = world.runs(world.fixture.application_id).await;
    assert_eq!(runs[0].status, "sent");
    assert_eq!(
        sender.sent()[0].email.idempotency_key().as_str(),
        runs[0].id.to_string()
    );
}

#[derive(Default)]
struct HeldSender {
    sender: ats_core::email::RecordingEmailSender,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl ats_core::email::EmailSender for HeldSender {
    fn send(
        &self,
        email: ats_core::email::OutboundEmail,
    ) -> ats_core::email::BoxFuture<
        '_,
        Result<ats_core::email::SentEmail, ats_core::email::EmailError>,
    > {
        Box::pin(async move {
            self.started.notify_one();
            self.release.notified().await;
            self.sender.send(email).await
        })
    }
}

#[tokio::test]
async fn concurrent_deliveries_leave_a_live_claim_alone() {
    let world = World::new().await;
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    let sender = HeldSender::default();
    let second = async {
        sender.started.notified().await;
        assert!(world.deliver(&sender, input).await.is_err());
        sender.release.notify_one();
    };
    let (first, ()) = tokio::join!(world.deliver(&sender, input), second);
    first.unwrap();
    assert_eq!(sender.sender.sent().len(), 1);
    world.deliver(&sender, input).await.unwrap();
    assert_eq!(sender.sender.sent().len(), 1);
}

async fn erase_candidate(world: &World) {
    let erasure =
        ats_core::privacy::erasure::Erasure::new(world.pool.clone(), testing::digest_keys());
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    erasure
        .erase(
            &mut tx,
            &ats_core::privacy::registry::CandidateRef {
                business_unit_id: world.unit,
                candidate_id: world.fixture.candidate_id,
                at: "2028-01-01T00:00:00Z".parse().unwrap(),
            },
            ats_core::privacy::erasure::Requester::Staff(world.user),
            None,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn email_audits(world: &World) -> Vec<serde_json::Value> {
    testing::snapshot(&world.pool, "audit_logs")
        .await
        .into_iter()
        .map(|row| serde_json::from_str::<serde_json::Value>(&row).unwrap())
        .filter(|row| row["action"] == "automation.email_sent")
        .collect()
}

#[tokio::test]
async fn erasure_during_send_preserves_evidence_and_fences_the_result() {
    let world = World::new().await;
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    let sender = HeldSender::default();
    let erase = async {
        sender.started.notified().await;
        erase_candidate(&world).await;
        sender.release.notify_one();
    };
    let (first, ()) = tokio::join!(world.deliver(&sender, input), erase);
    first.unwrap();
    assert_eq!(sender.sender.sent().len(), 1);
    let runs = world.runs(world.fixture.application_id).await;
    assert_eq!(runs[0].status, "skipped");
    assert_eq!(runs[0].outcome_code.as_deref(), Some("candidate_erased"));
    let rows = email_audits(&world).await;
    assert_eq!(rows.len(), 2);
    for outcome in ["possibly_sent_after_erasure", "sent_after_erasure"] {
        assert!(rows.iter().any(|row| row["details"]["outcome"] == outcome));
    }
    for row in rows {
        let row = row.to_string();
        for canary in [
            "Welcome Candidate",
            "first@example.com",
            "Thank you for applying",
        ] {
            assert!(!row.contains(canary));
        }
    }
    world.deliver(&sender, input).await.unwrap();
    assert_eq!(sender.sender.sent().len(), 1);
}

#[tokio::test]
async fn erasure_waits_for_the_guarded_claim_before_delivery() {
    use std::sync::Arc;
    let world = Arc::new(World::new().await);
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    let sender = Arc::new(HeldSender::default());
    let mut barrier = world.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *barrier)
        .await
        .unwrap();
    // Allow the run's FOR UPDATE but hold its claim UPDATE until erasure waits.
    sqlx::query("LOCK TABLE stage_automation_runs IN SHARE MODE")
        .execute(&mut *barrier)
        .await
        .unwrap();
    let erased = Arc::new(tokio::sync::Notify::new());
    // The future of a hooked delivery is not `Send`, so it runs on a blocking thread.
    let mut delivery = tokio::task::spawn_blocking({
        let world = world.clone();
        let sender = sender.clone();
        let erased = erased.clone();
        let runtime = tokio::runtime::Handle::current();
        move || {
            runtime.block_on(
                world.deliver_with_hook(sender.as_ref(), input, async || erased.notified().await),
            )
        }
    });
    testing::until_waiters_on_or_done(&world.pool, pid, 1, &mut delivery).await;
    let mut erasure = tokio::spawn({
        let world = world.clone();
        async move { erase_candidate(&world).await }
    });
    testing::until_waiters_on_or_done(&world.pool, pid, 2, &mut erasure).await;
    barrier.commit().await.unwrap();
    erasure.await.unwrap();
    erased.notify_one();
    // The recheck after the claim sees the erasure, so nothing reaches the sender. A send here
    // would stay held, so release it in advance and let the assertion report it.
    sender.release.notify_one();
    delivery.await.unwrap().unwrap();
    assert!(sender.sender.sent().is_empty());
    assert_eq!(
        world.runs(world.fixture.application_id).await[0].status,
        "skipped"
    );
    let rows = email_audits(&world).await;
    assert!(
        rows.iter()
            .any(|row| row["details"]["outcome"] == "possibly_sent_after_erasure")
    );
    assert!(
        !rows
            .iter()
            .any(|row| row["details"]["outcome"] == "sent_after_erasure")
    );
}

#[tokio::test]
async fn erasure_during_a_held_send_records_the_delivery() {
    use std::sync::Arc;
    let world = Arc::new(World::new().await);
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    let sender = Arc::new(HeldSender::default());
    let mut delivery = tokio::spawn({
        let world = world.clone();
        let sender = sender.clone();
        async move { world.deliver(sender.as_ref(), input).await }
    });
    tokio::select! {
        () = sender.started.notified() => {}
        result = &mut delivery => panic!("delivery finished before the send: {result:?}"),
    }
    erase_candidate(&world).await;
    sender.release.notify_one();
    delivery.await.unwrap().unwrap();
    assert_eq!(sender.sender.sent().len(), 1);
    assert_eq!(
        world.runs(world.fixture.application_id).await[0].status,
        "skipped"
    );
    let rows = email_audits(&world).await;
    for outcome in ["possibly_sent_after_erasure", "sent_after_erasure"] {
        assert!(rows.iter().any(|row| row["details"]["outcome"] == outcome));
    }
}

#[tokio::test]
async fn erased_candidate_has_no_deliverable_runs() {
    let world = World::new().await;
    world
        .configure(
            world.fixture.interview_stage_id,
            vec![candidate_email(), notification(vec![world.user])],
        )
        .await;
    let input = world.move_application().await;
    erase_candidate(&world).await;
    let sender = ats_core::email::RecordingEmailSender::new();
    world.deliver(&sender, input).await.unwrap();
    assert!(sender.sent().is_empty());
    let runs = world.runs(world.fixture.application_id).await;
    assert_eq!(runs.len(), 2);
    assert!(
        runs.iter().all(|run| run.status == "skipped"
            && run.outcome_code.as_deref() == Some("candidate_erased"))
    );
}

#[tokio::test]
async fn recovery_requeues_lost_pending_and_expired_claims_after_fifteen_minutes() {
    for expired in [false, true] {
        let world = World::new().await;
        world
            .configure(world.fixture.interview_stage_id, vec![candidate_email()])
            .await;
        let input = world.move_application().await;
        sqlx::query("UPDATE underway.task SET state = 'failed' WHERE task_queue_name = 'pipeline.stage_entry'")
            .execute(&world.pool).await.unwrap();
        if expired {
            let mut tx = world.pool.begin().await.unwrap();
            sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
                .bind(world.org.to_string())
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query("UPDATE stage_automation_runs SET status = 'sending', attempts = 1,
                claim_token = gen_random_uuid(), claimed_until = clock_timestamp() - interval '1 second'
                WHERE organization_id = $1 AND transition_id = $2")
                .bind(world.org.as_uuid()).bind(input.transition_id).execute(&mut *tx).await.unwrap();
            tx.commit().await.unwrap();
        }
        let clock = ats_core::ai::ManualClock::new(later());
        let timeout = std::time::Duration::from_secs(1);
        ats_core::pipeline::automations::recover(&world.pool, &clock, &world.queue, timeout)
            .await
            .unwrap();
        assert_eq!(world.queue_count().await, 1);
        clock.advance(std::time::Duration::from_secs(15 * 60));
        ats_core::pipeline::automations::recover(&world.pool, &clock, &world.queue, timeout)
            .await
            .unwrap();
        assert_eq!(world.queue_count().await, 2);
        ats_core::pipeline::automations::recover(&world.pool, &clock, &world.queue, timeout)
            .await
            .unwrap();
        assert_eq!(world.queue_count().await, 2);
        let sender = ats_core::email::RecordingEmailSender::new();
        world.deliver(&sender, input).await.unwrap();
        assert_eq!(sender.sent().len(), 1);
    }
}

#[tokio::test]
async fn recovery_distinguishes_live_reclaimable_and_exhausted_queue_attempts() {
    for (stale, exhausted, expected) in [(false, true, 1), (true, false, 1), (true, true, 2)] {
        let world = World::new().await;
        world
            .configure(world.fixture.interview_stage_id, vec![candidate_email()])
            .await;
        world.move_application().await;
        sqlx::query(
            "UPDATE underway.task SET state = 'in_progress', last_heartbeat_at =
            CASE WHEN $1 THEN clock_timestamp() - heartbeat - interval '1 second'
                 ELSE clock_timestamp() END WHERE task_queue_name = 'pipeline.stage_entry'",
        )
        .bind(stale)
        .execute(&world.pool)
        .await
        .unwrap();
        if exhausted {
            sqlx::query(
                "INSERT INTO underway.task_attempt (task_id, task_queue_name, attempt_number)
                SELECT t.id, t.task_queue_name, attempt FROM underway.task t
                CROSS JOIN LATERAL generate_series(1, (t.retry_policy).max_attempts) attempt
                WHERE t.task_queue_name = 'pipeline.stage_entry'",
            )
            .execute(&world.pool)
            .await
            .unwrap();
        }
        let clock = ats_core::ai::ManualClock::new(later());
        clock.advance(std::time::Duration::from_secs(15 * 60));
        ats_core::pipeline::automations::recover(
            &world.pool,
            &clock,
            &world.queue,
            std::time::Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert_eq!(
            world.queue_count().await,
            expected,
            "stale={stale}, exhausted={exhausted}"
        );
    }
}

#[tokio::test]
async fn accepted_sends_still_have_audit_rows_when_result_writes_fail() {
    let world = World::new().await;
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    sqlx::raw_sql(
        "
        CREATE FUNCTION reject_automation_result() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF NEW.status = 'sent' THEN RAISE EXCEPTION 'test result failure'; END IF;
            RETURN NEW;
        END $$;
        CREATE TRIGGER reject_automation_result BEFORE UPDATE ON stage_automation_runs
            FOR EACH ROW EXECUTE FUNCTION reject_automation_result();
    ",
    )
    .execute(&world.pool)
    .await
    .unwrap();
    let sender = ats_core::email::RecordingEmailSender::new();
    for attempt in 1..=5 {
        assert!(world.deliver(&sender, input).await.is_err());
        assert_eq!(sender.sent().len(), attempt);
        assert_eq!(email_audits(&world).await.len(), attempt);
        let mut tx = world.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(world.org.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE stage_automation_runs SET claimed_until = clock_timestamp() - interval '1 second'
            WHERE organization_id = $1 AND transition_id = $2")
            .bind(world.org.as_uuid()).bind(input.transition_id).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    world.deliver(&sender, input).await.unwrap();
    assert_eq!(sender.sent().len(), 5);
    let runs = world.runs(world.fixture.application_id).await;
    assert_eq!(runs[0].status, "failed");
    assert_eq!(runs[0].outcome_code.as_deref(), Some("send_failed"));
}

struct SmtpRecorder {
    sender: ats_core::email::SmtpSender,
    id: std::sync::Mutex<Option<String>>,
}

impl ats_core::email::EmailSender for SmtpRecorder {
    fn send(
        &self,
        email: ats_core::email::OutboundEmail,
    ) -> ats_core::email::BoxFuture<
        '_,
        Result<ats_core::email::SentEmail, ats_core::email::EmailError>,
    > {
        Box::pin(async move {
            let sent = self.sender.send(email).await?;
            *self.id.lock().unwrap() = Some(sent.message_id.clone());
            Ok(sent)
        })
    }
}

#[tokio::test]
async fn candidate_email_uses_plain_text_and_candidate_name_cannot_inject_headers() {
    let world = World::new().await;
    let mut tx = world.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE candidates SET full_name = $3 WHERE organization_id = $1 AND id = $2")
        .bind(world.org.as_uuid())
        .bind(world.fixture.candidate_id.as_uuid())
        .bind("Candidate\nBcc: injected@example.test")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    let mailpit = testing::mailpit::Mailpit::from_env();
    let sender = SmtpRecorder {
        sender: ats_core::email::SmtpSender::new(
            &mailpit.smtp_settings(),
            ats_core::email::Mailbox::new("no-reply@example.test").unwrap(),
        )
        .unwrap(),
        id: std::sync::Mutex::new(None),
    };
    world.deliver(&sender, input).await.unwrap();
    let message_id = sender.id.lock().unwrap().clone().unwrap();
    let message = mailpit
        .find_by_message_id(&message_id, std::time::Duration::from_secs(10))
        .await;
    assert_eq!(
        message.to,
        vec![testing::mailpit::MailpitAddress::new(
            "",
            "first@example.com"
        )]
    );
    assert_eq!(
        message.subject,
        "Welcome Candidate Bcc: injected@example.test"
    );
    assert!(message.header("Bcc").is_empty());
    assert!(message.html.is_empty());
    assert_eq!(
        message.text.trim_end(),
        "Thank you for applying to Example job at pipeline-applications."
    );
}

#[tokio::test]
async fn a_notification_names_a_default_stage_by_its_en_us_label() {
    let world = World::new().await;
    world
        .configure(
            world.fixture.interview_stage_id,
            vec![notification(vec![world.user])],
        )
        .await;
    let input = world.move_application().await;
    let sender = ats_core::email::RecordingEmailSender::new();
    world.deliver(&sender, input).await.unwrap();
    let sent = sender.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].email.subject(), "Application entered Interview");
    assert!(
        sent[0]
            .email
            .text_body()
            .contains(" entered Interview for "),
        "{}",
        sent[0].email.text_body()
    );
}

#[tokio::test]
async fn two_automations_keep_independent_attempts() {
    let world = World::new().await;
    world
        .configure(
            world.fixture.interview_stage_id,
            vec![candidate_email(), notification(vec![world.user])],
        )
        .await;
    let input = world.move_application().await;
    let sender = FailingRecipient {
        sender: ats_core::email::RecordingEmailSender::new(),
        address: "first@example.com",
    };
    for attempt in 1..=5 {
        assert_eq!(world.deliver(&sender, input).await.is_ok(), attempt == 5);
        assert_eq!(sender.sender.sent().len(), 1);
    }
    let runs = world.runs(world.fixture.application_id).await;
    assert_eq!(runs.len(), 2);
    assert!(
        runs.iter()
            .any(|run| run.status == "failed" && run.automation_type == "send_candidate_email")
    );
    assert!(
        runs.iter()
            .any(|run| run.status == "sent" && run.automation_type == "notify_users")
    );
}

#[tokio::test]
async fn a_candidate_without_an_email_is_skipped() {
    let world = World::new().await;
    let mut tx = world.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let phone = "+14155550123";
    let digest = testing::digest_keys().proof_key_digest(world.org, ProofKind::Phone, phone);
    sqlx::query("UPDATE candidates SET email = NULL, phone = $3, phone_digest = $4 WHERE organization_id = $1 AND id = $2")
        .bind(world.org.as_uuid())
        .bind(world.fixture.candidate_id.as_uuid())
        .bind(phone)
        .bind(digest.as_bytes())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    let sender = ats_core::email::RecordingEmailSender::new();
    world.deliver(&sender, input).await.unwrap();
    assert!(sender.sent().is_empty());
    assert_eq!(
        world.runs(world.fixture.application_id).await[0]
            .outcome_code
            .as_deref(),
        Some("no_email")
    );
}

async fn expire_claim(world: &World, transition: Uuid) {
    let mut tx = world.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE stage_automation_runs SET claimed_until = clock_timestamp() - interval '1 second'
        WHERE organization_id = $1 AND transition_id = $2 AND status = 'sending'",
    )
    .bind(world.org.as_uuid())
    .bind(transition)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_delivery_too_late_to_send_leaves_the_run_for_recovery() {
    let world = World::new().await;
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    let sender = ats_core::email::RecordingEmailSender::new();
    let clock = ats_core::ai::ManualClock::new(later());
    let start = std::time::Instant::now();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let monotonic = || {
        if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            start
        } else {
            start + std::time::Duration::from_secs(60)
        }
    };
    let delivery = ats_core::pipeline::automations::Delivery {
        assessments: None,
        keys: &ats_core::testing::digest_keys(),
        sender: Some(&sender),
        clock: &clock,
        public_origin: Some("https://ats.example.test"),
        lock_timeout: std::time::Duration::from_secs(1),
        send_deadline: std::time::Duration::from_secs(5),
        monotonic: &monotonic,
    };
    assert!(
        ats_core::pipeline::automations::run_transition(&world.pool, &delivery, input)
            .await
            .is_err()
    );
    assert!(sender.sent().is_empty());
    assert_eq!(
        world.runs(world.fixture.application_id).await[0].status,
        "sending"
    );
    expire_claim(&world, input.transition_id).await;
    world.deliver(&sender, input).await.unwrap();
    assert_eq!(sender.sent().len(), 1);
}

#[tokio::test]
async fn a_late_result_cannot_overwrite_the_new_claims_result() {
    let world = World::new().await;
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    let first_sender = HeldSender::default();
    let next_sender = ats_core::email::RecordingEmailSender::new();
    let second = async {
        first_sender.started.notified().await;
        expire_claim(&world, input.transition_id).await;
        next_sender.fail_next(ats_core::email::EmailError::Unavailable);
        assert!(world.deliver(&next_sender, input).await.is_err());
        first_sender.release.notify_one();
    };
    let (first, ()) = tokio::join!(world.deliver(&first_sender, input), second);
    first.unwrap();
    assert_eq!(
        world.runs(world.fixture.application_id).await[0].status,
        "pending"
    );
    assert_eq!(first_sender.sender.sent().len(), 1);
    assert_eq!(
        email_audits(&world).await[0]["details"]["outcome"],
        "sent_superseded"
    );
    world.deliver(&next_sender, input).await.unwrap();
    assert_eq!(next_sender.sent().len(), 1);
}

#[tokio::test]
async fn erasure_audit_survives_a_delivery_audit_lock_timeout() {
    let world = World::new().await;
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    let sender = HeldSender::default();
    let clock = ats_core::ai::ManualClock::new(later());
    let start = std::time::Instant::now();
    let calls = std::sync::atomic::AtomicUsize::new(0);
    let monotonic = || {
        if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
            start
        } else {
            start + std::time::Duration::from_secs(60)
        }
    };
    let delivery = ats_core::pipeline::automations::Delivery {
        assessments: None,
        keys: &ats_core::testing::digest_keys(),
        sender: Some(&sender),
        clock: &clock,
        public_origin: Some("https://ats.example.test"),
        lock_timeout: std::time::Duration::from_millis(50),
        send_deadline: std::time::Duration::from_secs(5),
        monotonic: &monotonic,
    };
    let sending = ats_core::pipeline::automations::run_transition(&world.pool, &delivery, input);
    tokio::pin!(sending);
    tokio::select! {
        _ = sender.started.notified() => {},
        result = &mut sending => panic!("delivery completed too soon: {result:?}"),
    }
    let erasure =
        ats_core::privacy::erasure::Erasure::new(world.pool.clone(), testing::digest_keys());
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    erasure
        .erase(
            &mut tx,
            &ats_core::privacy::registry::CandidateRef {
                business_unit_id: world.unit,
                candidate_id: world.fixture.candidate_id,
                at: "2028-01-01T00:00:00Z".parse().unwrap(),
            },
            ats_core::privacy::erasure::Requester::Staff(world.user),
            None,
        )
        .await
        .unwrap();
    sender.release.notify_one();
    assert!(sending.await.is_err());
    tx.commit().await.unwrap();
    assert_eq!(sender.sender.sent().len(), 1);
    assert_eq!(
        email_audits(&world).await[0]["details"]["outcome"],
        "possibly_sent_after_erasure"
    );
    assert_eq!(
        world.runs(world.fixture.application_id).await[0].status,
        "skipped"
    );
}

#[tokio::test]
async fn bulk_move_enqueues_only_released_applications_and_release_never_replays_a_move() {
    let world = World::new().await;
    jobs::testing::set_job_status(&world.pool, world.job(), JobStatus::Open, before()).await;
    world
        .configure(world.fixture.applied_stage_id, vec![candidate_email()])
        .await;
    world
        .configure(
            world.fixture.interview_stage_id,
            vec![candidate_email(), notification(vec![world.user])],
        )
        .await;
    let candidate = testing::insert_candidate(
        &world.pool,
        world.org,
        world.unit,
        world.user,
        "Held",
        "held@example.test",
        before(),
    )
    .await;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let held = applications::create(
        &mut tx,
        world.unit,
        Intake {
            job: world.job(),
            candidate,
            created_by: CreatedBy::User(world.user),
            dispatch: Dispatch::Hold,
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

    let mut batch = world.movement(world.fixture.application_id);
    batch.job = Some(world.job());
    batch.items.push(MoveItem {
        application: held,
        from_stage: PipelineStageId::from_uuid(world.fixture.applied_stage_id),
        expected_revision: 0,
    });
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    applications::move_stage(&mut tx, world.unit, batch, &world.queue)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(world.queue_count().await, 1);
    assert_eq!(world.runs(world.fixture.application_id).await.len(), 2);
    assert!(world.runs(held.as_uuid()).await.is_empty());
    let transition = testing::pipeline::queued_stage_entry_jobs(&world.pool).await[0];
    let sender = ats_core::email::RecordingEmailSender::new();
    world
        .deliver(
            &sender,
            ats_core::pipeline::automations::StageEntryInput {
                organization_id: world.org.as_uuid(),
                transition_id: transition,
            },
        )
        .await
        .unwrap();
    assert_eq!(sender.sent().len(), 2);
    assert!(
        sender
            .sent()
            .iter()
            .all(|message| message.email.to()[0].address() != "held@example.test")
    );

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    assert!(
        applications::release(&mut tx, world.unit, held, later(), &world.queue)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(world.queue_count().await, 1);
    assert!(world.runs(held.as_uuid()).await.is_empty());

    let mut movement = world.movement(held.as_uuid());
    movement.to_stage = PipelineStageId::from_uuid(world.fixture.applied_stage_id);
    movement.items[0].from_stage = PipelineStageId::from_uuid(world.fixture.interview_stage_id);
    movement.items[0].expected_revision = 1;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    applications::move_stage(&mut tx, world.unit, movement, &world.queue)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(world.queue_count().await, 2);
    assert_eq!(world.runs(held.as_uuid()).await.len(), 1);
}

#[test]
fn run_reads_and_worker_payloads_are_isolated_for_generated_foreign_scopes() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (world, input, other_org, other_unit) = runtime.block_on(async {
        let world = World::new().await;
        world
            .configure(world.fixture.interview_stage_id, vec![candidate_email()])
            .await;
        let input = world.move_application().await;
        let (other_org, other_unit) =
            testing::create_organization(&world.pool, "foreign-runs").await;
        (world, input, other_org, other_unit)
    });
    TestRunner::new(Config::with_cases(24))
        .run(
            &(0_u8..3, 0_u8..3, any::<[u8; 16]>()),
            |(org_case, unit_case, bytes)| {
                runtime.block_on(async {
                    let generated = Uuid::from_bytes(bytes);
                    let org = match org_case {
                        0 => world.org,
                        1 => other_org,
                        _ => OrganizationId::from_uuid(generated),
                    };
                    let unit = match unit_case {
                        0 => world.unit,
                        1 => other_unit,
                        _ => BusinessUnitId::from_uuid(generated),
                    };
                    let mut tx = testing::tenant_tx(&world.pool, org).await;
                    let rows = repo::stage_automation_runs::summaries(
                        &mut tx,
                        unit,
                        world.fixture.application_id,
                    )
                    .await
                    .unwrap();
                    prop_assert_eq!(
                        rows.len(),
                        usize::from(org == world.org && unit == world.unit)
                    );
                    tx.commit().await.unwrap();
                    if org != world.org {
                        let sender = ats_core::email::RecordingEmailSender::new();
                        world
                            .deliver(
                                &sender,
                                ats_core::pipeline::automations::StageEntryInput {
                                    organization_id: org.as_uuid(),
                                    ..input
                                },
                            )
                            .await
                            .unwrap();
                        prop_assert!(sender.sent().is_empty());
                    }
                    Ok(())
                })
            },
        )
        .unwrap();
    runtime.block_on(world.pool.close());
}

#[tokio::test]
async fn held_bulk_moves_leave_no_runs_for_delivery_or_recovery() {
    let world = World::new().await;
    jobs::testing::set_job_status(&world.pool, world.job(), JobStatus::Open, before()).await;
    world
        .configure(
            world.fixture.interview_stage_id,
            vec![candidate_email(), notification(vec![world.user])],
        )
        .await;
    let mut items = Vec::new();
    for email in ["held-one@example.test", "held-two@example.test"] {
        let candidate = testing::insert_candidate(
            &world.pool,
            world.org,
            world.unit,
            world.user,
            "Held",
            email,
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
        items.push(MoveItem {
            application: id,
            from_stage: PipelineStageId::from_uuid(world.fixture.applied_stage_id),
            expected_revision: 0,
        });
    }
    let ids: Vec<_> = items.iter().map(|item| item.application).collect();
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    applications::move_stage(
        &mut tx,
        world.unit,
        Move {
            job: Some(world.job()),
            to_stage: PipelineStageId::from_uuid(world.fixture.interview_stage_id),
            items,
            moved_by: CreatedBy::User(world.user).into(),
            trace_id: None,
            at: later(),
            candidate_message_provenance: None,
        },
        &world.queue,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let sender = ats_core::email::RecordingEmailSender::new();
    for id in ids {
        let mut tx = testing::tenant_tx(&world.pool, world.org).await;
        let transition =
            repo::applications::history(&mut tx, world.unit, world.job(), id.as_uuid())
                .await
                .unwrap()[0]
                .id;
        tx.commit().await.unwrap();
        assert!(world.runs(id.as_uuid()).await.is_empty());
        world
            .deliver(
                &sender,
                ats_core::pipeline::automations::StageEntryInput {
                    organization_id: world.org.as_uuid(),
                    transition_id: transition.as_uuid(),
                },
            )
            .await
            .unwrap();
    }
    let clock = ats_core::ai::ManualClock::new(later());
    clock.advance(std::time::Duration::from_secs(3600));
    ats_core::pipeline::automations::recover(
        &world.pool,
        &clock,
        &world.queue,
        std::time::Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert!(sender.sent().is_empty());
    assert_eq!(world.queue_count().await, 0);
}

#[tokio::test]
async fn release_after_erasure_never_enqueues_the_creation_transition() {
    let world = World::new().await;
    jobs::testing::set_job_status(&world.pool, world.job(), JobStatus::Open, before()).await;
    world
        .configure(world.fixture.applied_stage_id, vec![candidate_email()])
        .await;
    let candidate = testing::insert_candidate(
        &world.pool,
        world.org,
        world.unit,
        world.user,
        "Held",
        "erased-held@example.test",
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
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let erasure =
        ats_core::privacy::erasure::Erasure::new(world.pool.clone(), testing::digest_keys());
    erasure
        .erase(
            &mut tx,
            &ats_core::privacy::registry::CandidateRef {
                business_unit_id: world.unit,
                candidate_id: candidate,
                at: "2028-01-01T00:00:00Z".parse().unwrap(),
            },
            ats_core::privacy::erasure::Requester::Staff(world.user),
            None,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    assert!(
        applications::release(&mut tx, world.unit, id, later(), &world.queue)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert!(world.runs(id.as_uuid()).await.is_empty());
    assert_eq!(world.queue_count().await, 0);
}

#[tokio::test]
async fn run_status_constraints_refuse_incomplete_claims_and_invalid_attempts() {
    let world = World::new().await;
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    for assignment in [
        "status = 'sending'",
        "claim_token = gen_random_uuid()",
        "claimed_until = clock_timestamp()",
        "attempts = 6",
        "status = 'sent'",
        "status = 'unknown'",
        "recipient_user_id = gen_random_uuid()",
    ] {
        let mut tx = world.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(world.org.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        let result = sqlx::query(&format!("UPDATE stage_automation_runs SET {assignment} WHERE organization_id = $1 AND transition_id = $2"))
            .bind(world.org.as_uuid()).bind(input.transition_id).execute(&mut *tx).await.unwrap_err();
        assert_eq!(
            result.as_database_error().unwrap().code().as_deref(),
            Some("23514")
        );
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn erasure_with_the_candidate_lock_beats_a_waiting_delivery() {
    let world = World::new().await;
    world
        .configure(world.fixture.interview_stage_id, vec![candidate_email()])
        .await;
    let input = world.move_application().await;
    let sender = std::sync::Arc::new(ats_core::email::RecordingEmailSender::new());
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let pid = testing::backend_pid(&mut tx).await;
    let erasure =
        ats_core::privacy::erasure::Erasure::new(world.pool.clone(), testing::digest_keys());
    erasure
        .erase(
            &mut tx,
            &ats_core::privacy::registry::CandidateRef {
                business_unit_id: world.unit,
                candidate_id: world.fixture.candidate_id,
                at: "2028-01-01T00:00:00Z".parse().unwrap(),
            },
            ats_core::privacy::erasure::Requester::Staff(world.user),
            None,
        )
        .await
        .unwrap();
    let mut task = tokio::spawn({
        let pool = world.pool.clone();
        let sender = sender.clone();
        async move {
            let clock = ats_core::ai::ManualClock::new(later());
            ats_core::pipeline::automations::run_transition(
                &pool,
                &ats_core::pipeline::automations::Delivery {
                    assessments: None,
                    keys: &ats_core::testing::digest_keys(),
                    sender: Some(sender.as_ref()),
                    clock: &clock,
                    public_origin: Some("https://ats.example.test"),
                    lock_timeout: std::time::Duration::from_secs(5),
                    send_deadline: std::time::Duration::from_secs(5),
                    monotonic: &std::time::Instant::now,
                },
                input,
            )
            .await
        }
    });
    testing::until_waiters_on_or_done(&world.pool, pid, 1, &mut task).await;
    tx.commit().await.unwrap();
    let _ = task.await.unwrap();
    world.deliver(sender.as_ref(), input).await.unwrap();
    assert!(sender.sent().is_empty());
    assert_eq!(
        world.runs(world.fixture.application_id).await[0]
            .outcome_code
            .as_deref(),
        Some("candidate_erased")
    );
}

fn application_ids(poll: &ats_core::pipeline::events::Poll) -> Vec<Uuid> {
    poll.events
        .iter()
        .flat_map(|event| event.application_ids.iter().copied())
        .collect()
}

/// Polls from `after` until events arrive. A horizon above `due` with nothing delivered is a
/// lost row, not a late one.
async fn next_events(
    pool: &sqlx::PgPool,
    after: ats_core::pipeline::events::Position,
    due: i64,
) -> ats_core::pipeline::events::Poll {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut ticks = tokio::time::interval(std::time::Duration::from_millis(50));
        loop {
            ticks.tick().await;
            let poll = ats_core::pipeline::events::poll_after(pool, after)
                .await
                .unwrap();
            if !poll.events.is_empty() {
                break poll;
            }
            assert!(poll.horizon <= due, "a row below the horizon is missing");
        }
    })
    .await
    .expect("event deadline")
}

#[tokio::test]
async fn live_poll_never_passes_an_uncommitted_writer_and_replay_keeps_the_frontier() {
    use ats_core::pipeline::events::{self, EventKind, NewEvent, Position};
    let world = World::new().await;
    let start = Position::at_horizon(0);
    let mut first = testing::tenant_tx(&world.pool, world.org).await;
    let mut second = testing::tenant_tx(&world.pool, world.org).await;
    let mut between = world.pool.begin().await.unwrap();
    let ids = [Uuid::new_v4(), Uuid::new_v4()];
    events::record(
        &mut first,
        world.unit,
        world.job(),
        NewEvent::new(EventKind::ApplicationsMoved).applications([ids[0]]),
    )
    .await
    .unwrap();
    // A transaction whose ID lies between the two writers, held open: the horizon can then
    // pass the first writer and not the second (ADR 0009 §2).
    let between_xid: i64 = sqlx::query_scalar("SELECT pg_current_xact_id()::text::bigint")
        .fetch_one(&mut *between)
        .await
        .unwrap();
    events::record(
        &mut second,
        world.unit,
        world.job(),
        NewEvent::new(EventKind::ApplicationsMoved).applications([ids[1]]),
    )
    .await
    .unwrap();
    second.commit().await.unwrap();
    let held = events::poll_after(&world.pool, start).await.unwrap();
    assert!(held.events.is_empty());
    assert!(held.oldest_pending_secs.is_some());
    first.commit().await.unwrap();
    // Each row stores its writer's own transaction ID.
    let written: Vec<serde_json::Value> = testing::snapshot(&world.pool, "pipeline_events")
        .await
        .iter()
        .map(|row| serde_json::from_str(row).unwrap())
        .collect();
    let writer = |application: Uuid| -> i64 {
        written
            .iter()
            .find(|row| row["application_ids"] == serde_json::json!([application]))
            .and_then(|row| row["tx_id"].as_i64())
            .unwrap()
    };
    let (first_xid, second_xid) = (writer(ids[0]), writer(ids[1]));
    assert!(first_xid < between_xid && between_xid < second_xid);

    // Other databases on this cluster can still hold the snapshot horizon.
    let first_poll = next_events(&world.pool, start, first_xid).await;
    assert_eq!(application_ids(&first_poll), ids[..1]);
    assert!(first_poll.horizon <= between_xid);
    let cursor = first_poll.events[0].position;
    between.rollback().await.unwrap();
    // A horizon past the second writer's own ID must deliver its row in that same poll.
    let poll = next_events(&world.pool, cursor, second_xid).await;
    assert_eq!(application_ids(&poll), ids[1..]);
    let through = Position::at_horizon(poll.horizon);
    let replay = events::replay(&world.pool, world.org, world.job(), cursor, through, 1001)
        .await
        .unwrap();
    assert_eq!(replay.events, poll.events);
    // An older sample below the first writer protects both rows even if
    // created_at predates the retention interval.
    sqlx::query("INSERT INTO pipeline_event_horizons VALUES (now() - interval '20 minutes', $1)")
        .bind(held.horizon)
        .execute(&world.pool)
        .await
        .unwrap();
    assert_eq!(events::sweep(&world.pool).await.unwrap(), 0);
    sqlx::query("INSERT INTO pipeline_event_horizons VALUES (now() - interval '16 minutes', $1)")
        .bind(poll.horizon)
        .execute(&world.pool)
        .await
        .unwrap();
    // A row lock stalls deletion after publication of the frontier. A reader
    // starting in that window must observe the gap even with both rows intact.
    let mut blocker = world.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.to_string())
        .execute(&mut *blocker)
        .await
        .unwrap();
    let locked = sqlx::query(
        "SELECT id FROM pipeline_events WHERE organization_id = $1 AND job_id = $2 FOR UPDATE",
    )
    .bind(world.org.as_uuid())
    .bind(world.job().as_uuid())
    .fetch_all(&mut *blocker)
    .await
    .unwrap();
    assert_eq!(locked.len(), 2);
    let sweep_pool = world.pool.clone();
    let sweeping = tokio::spawn(async move { events::sweep(&sweep_pool).await });
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while events::read_frontier(&world.pool).await.unwrap() < poll.horizon {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let racing = events::replay(&world.pool, world.org, world.job(), start, through, 1001)
        .await
        .unwrap();
    assert_eq!(racing.frontier, poll.horizon);
    assert_eq!(racing.events.len(), 2);
    blocker.rollback().await.unwrap();
    assert_eq!(sweeping.await.unwrap().unwrap(), 2);
    sqlx::query("UPDATE pipeline_event_horizons SET sampled_at = sampled_at - interval '2 hours'")
        .execute(&world.pool)
        .await
        .unwrap();
    events::sweep(&world.pool).await.unwrap();
    let empty = events::replay(&world.pool, world.org, world.job(), start, through, 1001)
        .await
        .unwrap();
    assert!(empty.events.is_empty());
    assert_eq!(empty.frontier, poll.horizon);
}

thread_local! {
    /// The statements SQLx ran on this thread; a `tokio::test` runs on one thread.
    static STATEMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct CountStatements;

/// The catalog reads SQLx runs when a connection first meets a database type. Which pooled
/// connection a move gets decides whether they run, so they are not statements of the move.
const TYPE_LOOKUPS: [&str; 3] = [
    "SELECT $1::regtype::oid",
    "SELECT oid::regtype::text, typtype",
    "SELECT attname, atttypid FROM",
];

#[derive(Default)]
struct TypeLookup(bool);

impl tracing::field::Visit for TypeLookup {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0 |= field.name() == "summary"
            && TYPE_LOOKUPS.iter().any(|lookup| value.starts_with(lookup));
    }

    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CountStatements {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            let mut lookup = TypeLookup::default();
            event.record(&mut lookup);
            if !lookup.0 {
                STATEMENTS.set(STATEMENTS.get() + 1);
            }
        }
    }
}

/// Creates `count` released applications in the first stage, bulk moves them to a stage with
/// automations, and returns the number of statements the move ran.
async fn statements_of_a_bulk_move(count: usize) -> usize {
    use tracing_subscriber::layer::SubscriberExt as _;

    // Global, because a scoped subscriber races the tests that run beside this one for the
    // cached interest of SQLx's event.
    static SUBSCRIBE: std::sync::Once = std::sync::Once::new();
    SUBSCRIBE.call_once(|| {
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry().with(CountStatements),
        )
        .expect("no other test in this binary sets the global subscriber");
    });

    let world = World::new().await;
    jobs::testing::set_job_status(&world.pool, world.job(), JobStatus::Open, before()).await;
    world
        .configure(
            world.fixture.interview_stage_id,
            vec![candidate_email(), notification(vec![world.user])],
        )
        .await;
    let mut items = Vec::new();
    for index in 0..count {
        let candidate = testing::insert_candidate(
            &world.pool,
            world.org,
            world.unit,
            world.user,
            "Moved",
            &format!("moved-{index}@example.test"),
            before(),
        )
        .await;
        let mut tx = testing::tenant_tx(&world.pool, world.org).await;
        let application = applications::create(
            &mut tx,
            world.unit,
            Intake {
                job: world.job(),
                candidate,
                created_by: CreatedBy::User(world.user),
                dispatch: Dispatch::Enqueue,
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
        items.push(MoveItem {
            application,
            from_stage: PipelineStageId::from_uuid(world.fixture.applied_stage_id),
            expected_revision: 0,
        });
    }
    let mut batch = world.movement(world.fixture.application_id);
    batch.job = Some(world.job());
    batch.items = items;
    let queued = world.queue_count().await;

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let ran_before = STATEMENTS.get();
    applications::move_stage(&mut tx, world.unit, batch, &world.queue)
        .await
        .unwrap();
    let statements = STATEMENTS.get() - ran_before;
    tx.commit().await.unwrap();
    assert_eq!(world.queue_count().await - queued, count);
    statements
}

#[tokio::test]
async fn a_bulk_move_runs_the_same_number_of_statements_for_any_number_of_applications() {
    let few = statements_of_a_bulk_move(2).await;
    let many = statements_of_a_bulk_move(12).await;
    assert!(few > 0, "no statement was observed");
    assert_eq!(many, few);
}

#[tokio::test]
async fn imported_notice_holds_only_candidate_email_and_wakes_or_skips_the_run() {
    use ats_core::{
        email::RecordingEmailSender,
        privacy::notice::{NoticeState, NoticeStatus},
        repo::outreach::{self, Facts, ProfileWrite, notice},
    };
    for (accepted, bounce, before_result, phone) in [
        (true, false, false, false),
        (true, true, false, false),
        (true, true, false, true),
        (true, true, true, true),
        (false, false, false, false),
    ] {
        let world = World::new().await;
        let candidate = world.fixture.candidate_id;
        let due = ats_core::outreach::notice_deadline(later());
        let mut tx = testing::tenant_tx(&world.pool, world.org).await;
        if phone {
            let mut fields = repo::candidates::get_for_update(&mut tx, world.unit, candidate)
                .await
                .unwrap()
                .unwrap()
                .fields()
                .unwrap();
            fields.phone = Some("+14155550123".into());
            repo::candidates::update(
                &mut tx,
                &testing::digest_keys(),
                world.unit,
                candidate,
                &fields,
                later(),
                due,
            )
            .await
            .unwrap();
        }
        repo::privacy_notice::put(
            &mut tx,
            world.unit,
            candidate,
            &NoticeState {
                status: Some(NoticeStatus::Pending),
                due_at: Some(due),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        outreach::save_profile(
            &mut tx,
            world.unit,
            candidate,
            ProfileWrite {
                facts: &Facts::default(),
                basis: None,
                due_at: Some(due),
                by: CreatedBy::User(world.user),
                at: later(),
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        world
            .configure(
                world.fixture.interview_stage_id,
                vec![candidate_email(), notification(vec![world.user])],
            )
            .await;
        let input = world.move_application().await;
        let sender = RecordingEmailSender::new();
        world.deliver(&sender, input).await.unwrap();
        assert_eq!(sender.sent().len(), 1);
        assert_eq!(
            sender.sent()[0].email.to()[0].address(),
            "owner@example.com"
        );
        // The task ran, as its worker would record it.
        testing::system_execute(
            &world.pool,
            "DELETE FROM underway.task WHERE task_queue_name = 'pipeline.stage_entry'",
        )
        .await;
        let runs = world.runs(world.fixture.application_id).await;
        assert!(runs.iter().any(|r| r.status == "pending"));
        let attempts = testing::system_scalar(&world.pool, &format!(
            "SELECT attempts::text FROM stage_automation_runs WHERE organization_id='{}' AND status='pending'",world.org
        )).await;
        assert_eq!(attempts.as_deref(), Some("0"));
        let mut worker = notice::Backstop {
            pool: world.pool.clone(),
            clock: std::sync::Arc::new(ats_core::ai::ManualClock::new(later())),
            email: None,
            hash: None,
            links: None,
            domain: None,
            phone: None,
            stages: std::sync::Arc::new(world.queue.clone()),
        };
        let notice_input = notice::Input {
            organization_id: world.org.as_uuid(),
            candidate_id: candidate.as_uuid(),
        };
        let mailpit = ats_core::testing::mailpit::Mailpit::from_env();
        let smtp = ats_core::email::SmtpSender::new(
            &mailpit.smtp_settings(),
            ats_core::email::Mailbox::new("notices@example.org").unwrap(),
        )
        .unwrap();
        let mail = std::sync::Arc::new(StageMail {
            smtp,
            ids: Default::default(),
        });
        if accepted {
            worker.hash = Some(testing::screening_hash_key());
            worker.links = ats_core::outreach::keys::LinkKeys::from_lookup(&|name| match name {
                "OUTREACH_LINK_KEY_ID" => Some("k1".into()),
                "OUTREACH_LINK_KEY" => Some("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=".into()),
                _ => None,
            })
            .unwrap();
            worker.domain = Some("example.org".into());
            worker.email = Some(ats_core::privacy::notice::Dispatcher {
                pool: world.pool.clone(),
                clock: worker.clock.clone(),
                sender: mail.clone(),
                keys: testing::digest_keys(),
                public_origin: "https://ats.example.test".into(),
                trusted_origins: vec![],
                recovery_origin: None,
            });
        }
        let channel = std::sync::Arc::new(ats_core::identity::RecordingCodeChannel::new());
        if phone {
            worker.phone = Some(ats_core::identity::notice::NoticeLane {
                outreach_hash: worker.hash.clone(),
                channel: channel.clone(),
                clock: worker.clock.clone(),
                origin: "https://ats.example.test".into(),
                stages: std::sync::Arc::new(ats_core::queue::NoStageEntry),
            });
        }
        let reject = async || {
            let message_id = mail.ids.lock().unwrap()[0].clone();
            use ats_core::outreach::inbound_email::{InboundEmailEvent, InboundEmailSource};
            let relay = testing::FakeInboundEmail {
                events: vec![InboundEmailEvent::Bounce {
                    original_message_id: message_id,
                    recipient: "first@example.com".into(),
                    permanent: true,
                }],
            };
            assert!(relay.verify(Some(b"fixture"), b""));
            notice::receive(
                &world.pool,
                worker.links.as_ref().unwrap(),
                worker.hash.as_ref().unwrap(),
                relay.parse(b"").unwrap(),
                later(),
            )
            .await
            .unwrap();
        };
        worker
            .deliver_with_hook(notice_input, async |boundary| {
                if before_result && boundary == notice::DeliveryBoundary::ProviderResult {
                    reject().await;
                }
            })
            .await
            .unwrap();
        if accepted {
            let ids = mail.ids.lock().unwrap().clone();
            assert_eq!(ids.len(), 1);
            let received = mailpit
                .find_by_message_id(&ids[0], std::time::Duration::from_secs(10))
                .await;
            assert_eq!(received.to[0].address, "first@example.com");
            assert!(received.text.contains("privacy"));
            assert!(
                ats_core::outreach::inbound_email::verify_notice_id(
                    worker.links.as_ref().unwrap(),
                    &received.message_id
                )
                .is_some()
            );
        }
        if !before_result {
            // A given or undeliverable notice wakes the waiting run.
            assert_eq!(world.queue_count().await, 1);
        }
        if bounce {
            let scheduled = || async {
                let mut tx = testing::tenant_tx(&world.pool, world.org).await;
                let at = outreach::profile(&mut tx, world.unit, candidate)
                    .await
                    .unwrap()
                    .unwrap()
                    .scheduled_at
                    .unwrap();
                tx.commit().await.unwrap();
                at.as_microsecond()
            };
            let window = due
                .checked_sub(jiff::SignedDuration::from_hours(168))
                .unwrap();
            if before_result {
                assert_eq!(scheduled().await, window.as_microsecond());
            }
            let clock = ats_core::ai::ManualClock::new(later());
            let delivery = ats_core::pipeline::automations::Delivery {
                assessments: None,
                keys: &testing::digest_keys(),
                sender: Some(mail.as_ref()),
                clock: &clock,
                public_origin: Some("https://ats.example.test"),
                lock_timeout: std::time::Duration::from_secs(1),
                send_deadline: std::time::Duration::from_secs(5),
                monotonic: &std::time::Instant::now,
            };
            if before_result {
                world.deliver(mail.as_ref(), input).await.unwrap();
            } else {
                ats_core::pipeline::automations::run_transition_with_hook(
                    &world.pool,
                    &delivery,
                    input,
                    async || {
                        reject().await;
                        assert_eq!(scheduled().await, window.as_microsecond());
                    },
                )
                .await
                .unwrap();
            }
            assert_eq!(mail.ids.lock().unwrap().len(), 1);
            assert!(
                world
                    .runs(world.fixture.application_id)
                    .await
                    .iter()
                    .any(|r| r.status == "pending")
            );
            assert_eq!(scheduled().await, later().as_microsecond());
            assert!(channel.sent().is_empty());
            worker.deliver(notice_input).await.unwrap();
            assert_eq!(mail.ids.lock().unwrap().len(), 1);
        }
        world.deliver(mail.as_ref(), input).await.unwrap();
        let runs = world.runs(world.fixture.application_id).await;
        if phone {
            assert_eq!(channel.sent().len(), 1);
            assert_eq!(channel.sent()[0].destination, "+14155550123");
        }
        if accepted && (!bounce || phone) {
            let ids = mail.ids.lock().unwrap().clone();
            assert_eq!(ids.len(), 2);
            let received = mailpit
                .find_by_message_id(&ids[1], std::time::Duration::from_secs(10))
                .await;
            assert_eq!(received.to[0].address, "first@example.com");
            assert!(received.subject.starts_with("Welcome"));
            assert!(runs.iter().any(|r| r.status == "sent"));
        } else if bounce {
            assert_eq!(mail.ids.lock().unwrap().len(), 1);
            assert!(
                runs.iter()
                    .any(|r| r.outcome_code.as_deref() == Some("notice_not_given"))
            );
        } else {
            assert!(mail.ids.lock().unwrap().is_empty());
            assert_eq!(sender.sent().len(), 1);
            assert!(
                runs.iter().any(|r| r.status == "skipped"
                    && r.outcome_code.as_deref() == Some("notice_not_given"))
            );
        }
    }
}

#[tokio::test]
async fn imported_notice_stage_rechecks_corrections_and_failure_at_the_provider_boundary() {
    use ats_core::{
        candidates::{
            Activity,
            write::{self, Change, Controller, Writer},
        },
        privacy::notice::{Dispatcher, NoticeOutcome, NoticeState, NoticeStatus},
        repo::outreach::{self, Facts, ProfileWrite, notice},
    };
    for case in ["email", "phone", "terminal", "attached", "legacy"] {
        let world = World::new().await;
        let candidate = world.fixture.candidate_id;
        let keys = testing::digest_keys();
        let attached = matches!(case, "attached" | "legacy");
        let due = ats_core::outreach::notice_deadline(later());
        let mut tx = testing::tenant_tx(&world.pool, world.org).await;
        let mut fields = repo::candidates::get_for_update(&mut tx, world.unit, candidate)
            .await
            .unwrap()
            .unwrap()
            .fields()
            .unwrap();
        if case == "phone" {
            fields.phone = Some("+14155550123".into());
            repo::candidates::update(&mut tx, &keys, world.unit, candidate, &fields, later(), due)
                .await
                .unwrap();
        }
        let (kind, address) = if case == "phone" {
            (ProofKind::Phone, "+14155550123")
        } else {
            (ProofKind::Email, "first@example.com")
        };
        let state = if case == "legacy" {
            NoticeState {
                status: Some(NoticeStatus::Pending),
                due_at: Some(due),
                legacy_redelivery: true,
                ..Default::default()
            }
        } else {
            NoticeState {
                status: Some(NoticeStatus::Sent),
                outcome: Some(if case == "phone" {
                    NoticeOutcome::Phone
                } else {
                    NoticeOutcome::Email
                }),
                at: Some(later()),
                due_at: Some(due),
                address: Some((
                    kind.as_str().into(),
                    keys.proof_key_digest(world.org, kind, address),
                )),
                ..Default::default()
            }
        };
        repo::privacy_notice::put(&mut tx, world.unit, candidate, &state)
            .await
            .unwrap();
        outreach::save_profile(
            &mut tx,
            world.unit,
            candidate,
            ProfileWrite {
                facts: &Facts::default(),
                basis: None,
                due_at: (!attached).then_some(due),
                by: CreatedBy::User(world.user),
                at: later(),
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        if !attached {
            let via = if case == "phone" {
                "notice_phone"
            } else {
                "notice_email"
            };
            let channel = if case == "phone" {
                ats_core::messaging::ChannelKind::Sms
            } else {
                ats_core::messaging::ChannelKind::Email
            };
            let hash = hex::encode(
                testing::screening_hash_key().address_digest(world.org, channel, address),
            );
            testing::system_execute(&world.pool, &format!(
                "UPDATE candidate_sourcing_profiles SET privacy_notice_given_at=clock_timestamp(),
                privacy_notice_via='{via}', privacy_notice_version=1, privacy_notice_address_kind='{}',
                privacy_notice_address_hash=decode('{hash}','hex') WHERE organization_id='{}' AND candidate_id='{candidate}'",
                kind.as_str(), world.org,
            )).await;
        }
        world
            .configure(world.fixture.interview_stage_id, vec![candidate_email()])
            .await;
        let input = world.move_application().await;
        let mailpit = testing::mailpit::Mailpit::from_env();
        let mail = std::sync::Arc::new(StageMail {
            smtp: ats_core::email::SmtpSender::new(
                &mailpit.smtp_settings(),
                ats_core::email::Mailbox::new("notices@example.org").unwrap(),
            )
            .unwrap(),
            ids: Default::default(),
        });
        let clock = std::sync::Arc::new(ats_core::ai::ManualClock::new(later()));
        let dispatcher = Dispatcher {
            pool: world.pool.clone(),
            clock: clock.clone(),
            sender: mail.clone(),
            keys: testing::digest_keys(),
            public_origin: "https://ats.example.test".into(),
            trusted_origins: vec![],
            recovery_origin: None,
        };
        let delivery = ats_core::pipeline::automations::Delivery {
            assessments: None,
            keys: &keys,
            sender: Some(mail.as_ref()),
            clock: clock.as_ref(),
            public_origin: Some("https://ats.example.test"),
            lock_timeout: std::time::Duration::from_secs(1),
            send_deadline: std::time::Duration::from_secs(5),
            monotonic: &std::time::Instant::now,
        };
        let attempt = std::sync::Mutex::new(None);
        let correct = async || {
            let mut tx = testing::tenant_tx(&world.pool, world.org).await;
            let current = repo::candidates::get_for_update(&mut tx, world.unit, candidate)
                .await
                .unwrap()
                .unwrap();
            let stored = current.fields().unwrap();
            let mut corrected = stored.clone();
            corrected.email = Some("corrected@example.com".into());
            let result = write::update(
                &mut tx,
                &Writer {
                    keys: &keys,
                    unit: world.unit,
                    actor: ats_core::privacy::audit::Actor::User(world.user),
                    trace_id: None,
                    at: later(),
                    code_channel: false,
                    email: true,
                    public_origin: Some("https://ats.example.test"),
                    deliver_notice: None,
                },
                Change {
                    current: &current,
                    stored: &stored,
                    fields: &corrected,
                    preferences: None,
                    controller: Controller {
                        country_code: "US",
                        retention_days: None,
                    },
                    activity: Activity::Keep,
                    resumes: None,
                },
            )
            .await
            .unwrap();
            *attempt.lock().unwrap() = result.after_commit.notice_attempt;
            tx.commit().await.unwrap();
            if case == "terminal" {
                let worker = notice::Backstop {
                    pool: world.pool.clone(),
                    clock: std::sync::Arc::new(ats_core::ai::ManualClock::new(due)),
                    email: None,
                    hash: None,
                    links: None,
                    domain: None,
                    phone: None,
                    stages: std::sync::Arc::new(world.queue.clone()),
                };
                worker
                    .deliver(notice::Input {
                        organization_id: world.org.as_uuid(),
                        candidate_id: candidate.as_uuid(),
                    })
                    .await
                    .unwrap();
            }
        };
        if case == "legacy" {
            world.deliver(mail.as_ref(), input).await.unwrap();
            assert!(mail.ids.lock().unwrap().is_empty());
            correct().await;
        } else {
            ats_core::pipeline::automations::run_transition_with_hook(
                &world.pool,
                &delivery,
                input,
                correct,
            )
            .await
            .unwrap();
        }
        let runs = world.runs(world.fixture.application_id).await;
        if case == "terminal" {
            assert!(mail.ids.lock().unwrap().is_empty());
            assert_eq!(runs[0].outcome_code.as_deref(), Some("notice_not_given"));
            continue;
        }
        if case != "phone" {
            assert!(mail.ids.lock().unwrap().is_empty());
            assert_eq!(runs[0].status, "pending");
            let gate = || async {
                let mut tx = testing::tenant_tx(&world.pool, world.org).await;
                let result = notice::gate(&mut tx, candidate, &keys).await.unwrap();
                tx.commit().await.unwrap();
                result
            };
            assert_eq!(gate().await, notice::Gate::Pending);
            if attached {
                let attempt = attempt.into_inner().unwrap().unwrap();
                dispatcher
                    .dispatch(world.org, world.unit, candidate, Some(attempt), None)
                    .await
                    .unwrap();
            } else {
                let worker = notice::Backstop {
                    pool: world.pool.clone(),
                    clock: clock.clone(),
                    email: Some(dispatcher),
                    hash: Some(testing::screening_hash_key()),
                    domain: Some("example.org".into()),
                    phone: None,
                    links: ats_core::outreach::keys::LinkKeys::from_lookup(&|name| match name {
                        "OUTREACH_LINK_KEY_ID" => Some("k1".into()),
                        "OUTREACH_LINK_KEY" => {
                            Some("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=".into())
                        }
                        _ => None,
                    })
                    .unwrap(),
                    stages: std::sync::Arc::new(world.queue.clone()),
                };
                clock.set(
                    due.checked_sub(jiff::SignedDuration::from_hours(168))
                        .unwrap(),
                );
                worker
                    .deliver(notice::Input {
                        organization_id: world.org.as_uuid(),
                        candidate_id: candidate.as_uuid(),
                    })
                    .await
                    .unwrap();
            }
            assert_eq!(gate().await, notice::Gate::Given, "{case}");
            let ids = mail.ids.lock().unwrap().clone();
            assert_eq!(ids.len(), 1);
            let notice = mailpit
                .find_by_message_id(&ids[0], std::time::Duration::from_secs(10))
                .await;
            assert_eq!(notice.to[0].address, "corrected@example.com");
            assert!(notice.text.contains("privacy"));
            world.deliver(mail.as_ref(), input).await.unwrap();
        }
        let ids = mail.ids.lock().unwrap().clone();
        assert_eq!(ids.len(), if case == "phone" { 1 } else { 2 });
        let stage = mailpit
            .find_by_message_id(ids.last().unwrap(), std::time::Duration::from_secs(10))
            .await;
        assert_eq!(stage.to[0].address, "corrected@example.com");
        assert!(stage.subject.starts_with("Welcome"));
    }
}

struct StageMail {
    smtp: ats_core::email::SmtpSender,
    ids: std::sync::Mutex<Vec<String>>,
}
impl ats_core::email::EmailSender for StageMail {
    fn send(
        &self,
        email: ats_core::email::OutboundEmail,
    ) -> ats_core::email::BoxFuture<
        '_,
        Result<ats_core::email::SentEmail, ats_core::email::EmailError>,
    > {
        Box::pin(async move {
            let sent = self.smtp.send(email).await?;
            self.ids.lock().unwrap().push(sent.message_id.clone());
            Ok(sent)
        })
    }
}
