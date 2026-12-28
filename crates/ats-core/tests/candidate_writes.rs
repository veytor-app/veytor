//! The switches of the shared candidate writes (ADR 0024 A2): `Skip` for automations, and the
//! activity `Now`, `At` or `Keep`.

use ats_core::auth::OrgRole;
use ats_core::candidates::write::{self, Change, Controller, NewCandidate, Writer, Written};
use ats_core::candidates::{
    Activity, CandidateDraft, ValidCandidate, ValidationContext, effective_profile, retention_days,
    retention_until, validate,
};
use ats_core::country_packs::CountryCode;
use ats_core::db;
use ats_core::ids::{
    ApplicationId, BusinessUnitId, CandidateId, JobId, OrganizationId, PipelineStageId, UserId,
};
use ats_core::jobs::{self, JobStatus};
use ats_core::pipeline::applications::{self, Dispatch, Intake, Move, MoveEffects, MoveItem};
use ats_core::pipeline::stages;
use ats_core::privacy::audit::Actor;
use ats_core::repo::{self, candidates::Candidate, candidates::CreatedBy};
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

fn long_ago() -> Timestamp {
    "2025-03-10T00:00:00Z".parse().unwrap()
}

fn before() -> Timestamp {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

fn later() -> Timestamp {
    "2026-02-01T00:00:00Z".parse().unwrap()
}

/// The retention date the unit of [`controller`] gives after activity at `at`.
fn retention_after(at: Timestamp) -> Timestamp {
    let profile = effective_profile(CountryCode::parse("US").unwrap(), None);
    retention_until(at, retention_days(&profile, controller().retention_days))
}

impl World {
    /// An open job with a notification on each of its two stages.
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, unit) = testing::create_organization(&pool, "candidate-writes").await;
        let user =
            testing::insert_user(&pool, org, "owner@example.com", OrgRole::Owner, None).await;
        let first = testing::insert_candidate(
            &pool,
            org,
            unit,
            user,
            "First",
            "first@example.com",
            before(),
        )
        .await;
        let fixture =
            testing::pipeline::insert_application(&pool, org, unit, first, user, before()).await;
        let queue = testing::pipeline::stage_entry_queue(&pool).await;
        let world = Self {
            pool,
            org,
            unit,
            user,
            fixture,
            queue,
            _database: database,
        };
        jobs::testing::set_job_status(&world.pool, world.job(), JobStatus::Open, before()).await;
        for stage in [
            world.fixture.applied_stage_id,
            world.fixture.interview_stage_id,
        ] {
            world.notify_on_entry(stage).await;
        }
        world
    }

    fn job(&self) -> JobId {
        JobId::from_uuid(self.fixture.job_id)
    }

    async fn notify_on_entry(&self, stage: Uuid) {
        let notification = stages::Automation::NotifyUsers {
            id: Uuid::new_v4(),
            user_ids: vec![self.user.as_uuid()],
            message: None,
        };
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        stages::update(
            &mut tx,
            self.unit,
            self.job(),
            PipelineStageId::from_uuid(stage),
            stages::StagePatch {
                name: None,
                after_stage_id: None,
                entry_automations: Some(vec![notification]),
                expected_entry_automations: None,
            },
            before(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    fn valid(&self, email: &str, phone: Option<&str>) -> ValidCandidate {
        validate(
            CandidateDraft {
                full_name: "Ana Souza".to_owned(),
                email: Some(email.to_owned()),
                phone: phone.map(str::to_owned),
                phone_country_code: None,
                tax_id: None,
                linkedin_url: None,
                postal_code: None,
                country_code: None,
                locale: None,
            },
            &ValidationContext {
                organization: self.org,
                unit_country: CountryCode::parse("US").unwrap(),
                keys: &testing::digest_keys(),
            },
        )
        .unwrap()
    }

    async fn create(&self, email: &str, activity: Activity, at: Timestamp) -> Written {
        let keys = testing::digest_keys();
        let fields = self.valid(email, None);
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let written = write::create(
            &mut tx,
            &writer(&keys, self.unit, self.user, at),
            NewCandidate {
                fields: &fields,
                preferences: None,
                controller: controller(),
                created_by: CreatedBy::User(self.user),
                activity,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        written
    }

    async fn add_phone(&self, id: CandidateId, activity: Activity, at: Timestamp) -> Candidate {
        let keys = testing::digest_keys();
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let current = repo::candidates::get_for_update(&mut tx, self.unit, id)
            .await
            .unwrap()
            .unwrap();
        let stored = current.fields().unwrap();
        let fields = ValidCandidate {
            phone: self.valid("any@example.com", Some("+15551230000")).phone,
            ..stored.clone()
        };
        let written = write::update(
            &mut tx,
            &writer(&keys, self.unit, self.user, at),
            Change {
                current: &current,
                stored: &stored,
                fields: &fields,
                preferences: None,
                controller: controller(),
                activity,
                resumes: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        written.candidate
    }

    async fn candidate(&self, id: CandidateId) -> Candidate {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        repo::candidates::get(&mut tx, self.unit, id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn apply(
        &self,
        candidate: CandidateId,
        dispatch: Dispatch,
        activity: Activity,
    ) -> ApplicationId {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let id = applications::create_with_activity(
            &mut tx,
            self.unit,
            Intake {
                job: self.job(),
                candidate,
                created_by: CreatedBy::User(self.user),
                dispatch,
                source: "staff",
                referral_link: None,
                trace_id: None,
                at: later(),
            },
            activity,
            &self.queue,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        id
    }

    async fn move_to(
        &self,
        application: ApplicationId,
        (from, to): (Uuid, Uuid),
        revision: i64,
        effects: MoveEffects,
    ) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        applications::move_stage_with(
            &mut tx,
            self.unit,
            Move {
                job: None,
                to_stage: PipelineStageId::from_uuid(to),
                items: vec![MoveItem {
                    application,
                    from_stage: PipelineStageId::from_uuid(from),
                    expected_revision: revision,
                }],
                moved_by: CreatedBy::User(self.user),
                trace_id: None,
                at: later(),
                candidate_message_provenance: None,
            },
            effects,
            Actor::User(self.user),
            &self.queue,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn runs(&self, application: ApplicationId) -> usize {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        repo::stage_automation_runs::summaries(&mut tx, self.unit, application.as_uuid())
            .await
            .unwrap()
            .len()
    }

    async fn jobs_queued(&self) -> usize {
        testing::pipeline::queued_stage_entry_jobs(&self.pool)
            .await
            .len()
    }

    async fn scalar(&self, sql: &str) -> String {
        testing::system_scalar(&self.pool, sql).await.unwrap()
    }
}

fn writer(
    keys: &ats_core::candidates::identity::DigestKeys,
    unit: BusinessUnitId,
    user: UserId,
    at: Timestamp,
) -> Writer<'_> {
    Writer {
        keys,
        unit,
        actor: Actor::User(user),
        trace_id: None,
        at,
        code_channel: false,
        email: false,
        public_origin: None,
        deliver_notice: None,
    }
}

fn controller() -> Controller<'static> {
    Controller {
        country_code: "US",
        retention_days: Some(90),
    }
}

#[tokio::test]
async fn skip_runs_nothing_holds_nothing_and_a_later_move_runs_the_new_stage() {
    let world = World::new().await;
    let candidate = world
        .create("skip@example.com", Activity::Now, later())
        .await
        .candidate
        .id;
    let applied = world.fixture.applied_stage_id;
    let interview = world.fixture.interview_stage_id;

    let id = world.apply(candidate, Dispatch::Skip, Activity::Now).await;
    let skip = MoveEffects {
        dispatch: Dispatch::Skip,
        activity: Activity::Now,
    };
    world.move_to(id, (applied, interview), 0, skip).await;

    assert_eq!(world.runs(id).await, 0);
    assert_eq!(world.jobs_queued().await, 0);
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let card = repo::applications::get_card(&mut tx, world.unit, id.as_uuid())
        .await
        .unwrap()
        .unwrap();
    assert!(!card.automations_held);
    drop(tx);
    // The events are those of any create and move.
    assert_eq!(
        world
            .scalar(
                "SELECT count(*)::text FROM pipeline_events
                 WHERE kind IN ('application_created', 'applications_moved')"
            )
            .await,
        "2"
    );

    let by_a_person = MoveEffects {
        dispatch: Dispatch::Enqueue,
        activity: Activity::Now,
    };
    world
        .move_to(id, (interview, applied), 1, by_a_person)
        .await;

    assert_eq!(world.runs(id).await, 1);
    assert_eq!(world.jobs_queued().await, 1);
}

#[tokio::test]
async fn at_sets_the_activity_and_the_retention_but_not_the_time_of_the_write() {
    let world = World::new().await;

    let candidate = world
        .create("dated@example.com", Activity::At(long_ago()), later())
        .await
        .candidate;

    assert_eq!(candidate.last_activity_at, long_ago());
    assert_eq!(candidate.retention_until, retention_after(long_ago()));
    assert_eq!(candidate.created_at, later());
    let notice = candidate.privacy_notice.unwrap();
    assert!(notice.due_at.unwrap() > later());

    world
        .apply(candidate.id, Dispatch::Skip, Activity::At(before()))
        .await;

    let candidate = world.candidate(candidate.id).await;
    assert_eq!(candidate.last_activity_at, before());
    assert_eq!(candidate.retention_until, retention_after(before()));
}

#[tokio::test]
async fn a_change_dated_before_the_last_activity_takes_neither_date_back() {
    let world = World::new().await;
    let created = world
        .create("back@example.com", Activity::Now, before())
        .await
        .candidate;

    world
        .add_phone(created.id, Activity::At(long_ago()), later())
        .await;

    let kept = world.candidate(created.id).await;
    assert_eq!(kept.last_activity_at, before());
    assert_eq!(kept.retention_until, retention_after(before()));
}

#[tokio::test]
async fn keep_leaves_both_dates_through_a_new_key_an_application_and_a_move() {
    let world = World::new().await;
    let created = world
        .create("kept@example.com", Activity::Now, before())
        .await
        .candidate;

    let changed = world.add_phone(created.id, Activity::Keep, later()).await;
    let id = world
        .apply(created.id, Dispatch::Skip, Activity::Keep)
        .await;
    let keep = MoveEffects {
        dispatch: Dispatch::Skip,
        activity: Activity::Keep,
    };
    let stages = (
        world.fixture.applied_stage_id,
        world.fixture.interview_stage_id,
    );
    world.move_to(id, stages, 0, keep).await;

    assert!(changed.phone.is_some());
    let kept = world.candidate(created.id).await;
    assert_eq!(kept.last_activity_at, before());
    assert_eq!(kept.retention_until, retention_after(before()));
    // The number mark is when the number was gained, not the last activity.
    let touched = world
        .scalar("SELECT extract(epoch FROM touched_at)::bigint::text FROM identity_number_marks")
        .await;
    assert_eq!(touched, later().as_second().to_string());
}
