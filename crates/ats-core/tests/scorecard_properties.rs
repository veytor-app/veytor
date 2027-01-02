//! Blind visibility, counter and lock-order regressions through the core's live operations.

use std::collections::{BTreeMap, BTreeSet};

use ats_core::auth::{
    OrgRole,
    permissions::BusinessUnitRole,
    sessions::{self, StaffPrincipal},
};
use ats_core::db;
use ats_core::ids::{
    ApplicationId, BusinessUnitId, CandidateId, JobId, OrganizationId, PipelineStageId, UserId,
};
use ats_core::jobs::{self, JobStatus, drafts::AttributeInput};
use ats_core::pipeline::applications::{self, Move, MoveItem};
use ats_core::privacy::{
    ExportAudience,
    erasure::{Erasure, ErasureStatus, Requester},
    registry::{CandidateRef, PROVIDERS},
};
use ats_core::repo::{self, candidates::CreatedBy};
use ats_core::scorecards::{
    PanelChange, Rating, Recommendation, ScorecardError, Submission, panel, submission, templates,
    view,
};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use proptest::prelude::*;
use sqlx::PgPool;
use uuid::Uuid;

fn at() -> Timestamp {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

struct World {
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    candidate: CandidateId,
    application: ApplicationId,
    stages: [PipelineStageId; 2],
    attribute: Uuid,
    queue: testing::pipeline::TestStageEntryQueue,
    _database: TestDatabase,
}

impl World {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, _) = testing::create_organization(&pool, "scorecard-properties").await;
        let unit = testing::create_business_unit(&pool, org, "EU unit").await;
        let owner =
            testing::insert_user(&pool, org, "owner@example.test", OrgRole::Owner, None).await;
        let candidate = testing::insert_candidate(
            &pool,
            org,
            unit,
            owner,
            "Candidate",
            "candidate@example.test",
            at(),
        )
        .await;
        let fixture =
            testing::pipeline::insert_application(&pool, org, unit, candidate, owner, at()).await;
        let stages = [
            PipelineStageId::from_uuid(fixture.applied_stage_id),
            PipelineStageId::from_uuid(fixture.interview_stage_id),
        ];
        let job = JobId::from_uuid(fixture.job_id);
        jobs::testing::set_job_status(&pool, job, JobStatus::Open, at()).await;
        let attribute = Uuid::new_v4();
        let mut tx = testing::tenant_tx(&pool, org).await;
        for stage in stages {
            templates::put(
                &mut tx,
                unit,
                job,
                stage,
                vec![AttributeInput {
                    id: Some(attribute),
                    name: "Communication".into(),
                    description: String::new(),
                    criterion_id: None,
                }],
                at(),
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let queue = testing::pipeline::stage_entry_queue(&pool).await;
        Self {
            pool,
            org,
            unit,
            owner,
            candidate,
            application: ApplicationId::from_uuid(fixture.application_id),
            stages,
            attribute,
            queue,
            _database: database,
        }
    }

    async fn principal(&self, user: UserId) -> StaffPrincipal {
        let token = testing::insert_session(&self.pool, self.org, user, at()).await;
        sessions::resolve(&self.pool, &token, at())
            .await
            .unwrap()
            .unwrap()
            .1
            .unwrap()
    }

    async fn user(&self, role: u8) -> StaffPrincipal {
        let (org_role, membership) = match role {
            0 => (OrgRole::Owner, None),
            1 => (OrgRole::Admin, None),
            2 => (OrgRole::Member, Some(BusinessUnitRole::Recruiter)),
            3 => (OrgRole::Member, Some(BusinessUnitRole::HiringManager)),
            _ => (OrgRole::Member, Some(BusinessUnitRole::Interviewer)),
        };
        let user = testing::insert_user(
            &self.pool,
            self.org,
            &format!("{}@example.test", Uuid::new_v4()),
            org_role,
            None,
        )
        .await;
        if let Some(role) = membership {
            testing::insert_membership(&self.pool, self.org, user, self.unit, role).await;
        }
        self.principal(user).await
    }

    fn panel(&self, stage: usize, users: Vec<UserId>) -> PanelChange {
        PanelChange {
            application: self.application,
            stage: self.stages[stage],
            user_ids: users,
            requested_by: CreatedBy::User(self.owner),
            at: at(),
            trace_id: None,
        }
    }

    fn input(&self, stage: usize, note: String) -> Submission {
        Submission {
            application: self.application,
            stage: self.stages[stage],
            ratings: vec![Rating {
                attribute_id: self.attribute,
                rating: Some(Recommendation::Yes),
                note: Some(note.clone()),
            }],
            recommendation: Recommendation::StrongYes,
            notes: Some(note),
            at: at(),
            trace_id: None,
        }
    }

    fn reference(&self) -> CandidateRef {
        CandidateRef {
            business_unit_id: self.unit,
            candidate_id: self.candidate,
            at: at(),
        }
    }

    async fn assert_counters(&self, expected: (i64, i64)) {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        let counts: (i64, i64) = sqlx::query_as(
            "SELECT count(id) FILTER (WHERE status = 'requested'),
                    count(id) FILTER (WHERE status = 'submitted')
             FROM scorecard_submissions
             WHERE organization_id = $1 AND business_unit_id = $2 AND application_id = $3",
        )
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(self.application.as_uuid())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(counts, expected);
        tx.rollback().await.unwrap();
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let card = repo::applications::get_card(&mut tx, self.unit, self.application.as_uuid())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                i64::from(card.scorecards_requested),
                i64::from(card.scorecards_submitted)
            ),
            counts
        );
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn arbitrary_panels_match_the_blind_visibility_model(
        generated in prop::collection::vec((0u8..5, prop::option::of(any::<bool>()), prop::option::of(any::<bool>())), 0..=5),
    ) {
        runtime().block_on(async {
            let world = World::new().await;
            // Every case includes a stage-A-only interviewer and a submitted stage-B
            // peer. The remaining readers may belong to either, both or neither panel.
            let mut model = vec![(4, [Some(true), None]), (4, [None, Some(true)])];
            model.extend(generated.into_iter().map(|(role, first, second)| (role, [first, second])));
            let mut readers = Vec::new();
            for (role, _) in &model {
                readers.push(world.user(*role).await);
            }
            for stage in 0..2 {
                let mut tx = testing::tenant_tx(&world.pool, world.org).await;
                let panelists = model.iter().zip(&readers)
                    .filter(|((_, submitted), _)| submitted[stage].is_some())
                    .map(|(_, reader)| reader.user_id()).collect();
                panel::set(&mut tx, world.unit, world.panel(stage, panelists)).await.unwrap();
                tx.commit().await.unwrap();
                for (index, (_, submitted)) in model.iter().enumerate() {
                    if submitted[stage] == Some(true) {
                        let mut tx = testing::tenant_tx(&world.pool, world.org).await;
                        submission::submit(&mut tx, world.unit, &readers[index],
                            world.input(stage, format!("canary-{stage}-{index}-end"))).await.unwrap();
                        tx.commit().await.unwrap();
                    }
                }
            }
            readers.push(world.principal(world.owner).await);
            model.push((0, [None, None]));
            readers.push(world.user(4).await);
            model.push((4, [None, None]));
            let provider = PROVIDERS.iter().find(|provider| provider.tables().contains(&"scorecard_submissions")).unwrap();
            for (reader, (role, own)) in readers.iter().zip(&model) {
                let read_all = *role < 4;
                let may_read = read_all || own.iter().any(Option::is_some);
                let mut tx = testing::tenant_tx(&world.pool, world.org).await;
                let result = view(&mut tx, world.unit, reader, world.application).await;
                let view_json = if may_read {
                    Some(serde_json::to_value(result.unwrap()).unwrap())
                } else {
                    assert!(matches!(result, Err(ScorecardError::NotFound)));
                    None
                };
                let export = provider.export(&mut tx, &world.reference(), &ExportAudience::Staff(reader.clone()), &Default::default()).await.unwrap();
                let section = &export["scorecards"];
                let exported = section["submissions"].as_array().unwrap();
                let omitted = section["omitted_stages"].as_array().unwrap();
                for stage in 0..2 {
                    let stage_id = world.stages[stage].to_string();
                    let may_see = match own[stage] {
                        Some(submitted) => submitted,
                        None => read_all,
                    };
                    let expected: Vec<_> = model.iter().enumerate()
                        .filter(|(_, (_, submitted))| submitted[stage] == Some(true) && may_see)
                        .map(|(index, _)| format!("canary-{stage}-{index}-end")).collect();
                    let stage_export: Vec<_> = exported.iter().filter(|row| row["stage_id"] == stage_id).collect();
                    assert_eq!(stage_export.len(), expected.len());
                    assert_eq!(omitted.iter().any(|row| row["stage_id"] == stage_id), own[stage] == Some(false));
                    if let Some(json) = &view_json {
                        let stage_view = json["stages"].as_array().unwrap().iter()
                            .find(|view| view["stage_id"] == stage_id).unwrap();
                        assert_eq!(stage_view["submissions"].as_array().unwrap().len(), expected.len());
                        let has_submissions = model.iter().any(|(_, submitted)| submitted[stage] == Some(true));
                        let locked = own[stage] == Some(false) || (own[stage].is_none() && !read_all && has_submissions);
                        assert_eq!(stage_view["locked"], locked);
                        if locked {
                            let serialized = stage_view.to_string();
                            assert!(!serialized.contains("ratings"));
                            assert!(!serialized.contains("recommendation"));
                            assert!(!serialized.contains("notes"));
                        }
                        for peer in 0..model.len() {
                            let marker = format!("canary-{stage}-{peer}-end");
                            assert_eq!(stage_view.to_string().contains(&marker), expected.contains(&marker));
                        }
                    }
                    for peer in 0..model.len() {
                        let marker = format!("canary-{stage}-{peer}-end");
                        assert_eq!(serde_json::to_string(&stage_export).unwrap().contains(&marker), expected.contains(&marker));
                    }
                }
                tx.commit().await.unwrap();
            }
        });
    }

    #[test]
    fn counters_equal_an_independent_recount_after_panels_submissions_moves_and_erasure(
        operations in prop::collection::vec((0u8..4, 0usize..2, 0usize..8), 1..18),
    ) {
        runtime().block_on(async {
            let world = World::new().await;
            let mut staff = Vec::new();
            for _ in 0..3 { staff.push(world.user(4).await); }
            let erasure = Erasure::new(world.pool.clone(), testing::digest_keys());
            let mut model: BTreeMap<(usize, usize), bool> = BTreeMap::new();
            let mut erased = false;
            let mut current = 0;
            let mut revision = 0;
            for (operation, stage, arg) in operations {
                let mut tx = testing::tenant_tx(&world.pool, world.org).await;
                match operation {
                    0 => {
                        let wanted: BTreeSet<_> = (0..3).filter(|index| arg & (1 << index) != 0).collect();
                        let result = panel::set(&mut tx, world.unit, world.panel(stage, wanted.iter().map(|index| staff[*index].user_id()).collect())).await;
                        if erased {
                            assert!(matches!(result, Err(ScorecardError::Anonymized)));
                        } else {
                            result.unwrap();
                            model.retain(|(s, user), submitted| *s != stage || *submitted || wanted.contains(user));
                            for user in wanted { model.entry((stage, user)).or_insert(false); }
                        }
                    }
                    1 => {
                        let index = arg % staff.len();
                        let result = submission::submit(&mut tx, world.unit, &staff[index], world.input(stage, "counter-canary".into())).await;
                        if erased {
                            assert!(matches!(result, Err(ScorecardError::Anonymized)));
                        } else {
                            match model.get_mut(&(stage, index)) {
                                None => assert!(matches!(result, Err(ScorecardError::NotPanelist))),
                                Some(true) => assert!(matches!(result, Err(ScorecardError::AlreadySubmitted))),
                                Some(submitted) => { result.unwrap(); *submitted = true; }
                            }
                        }
                    }
                    2 if current != stage => {
                        let moved = applications::move_stage(&mut tx, world.unit, Move {
                            job: None, to_stage: world.stages[stage],
                            items: vec![MoveItem { application: world.application, from_stage: world.stages[current], expected_revision: revision }],
                            moved_by: CreatedBy::User(world.owner).into(), trace_id: None, at: at(), candidate_message_provenance: None }, &world.queue).await;
                        if erased {
                            assert!(matches!(moved, Err(applications::ApplicationError::Anonymized)));
                        } else {
                            moved.unwrap();
                            current = stage;
                            revision += 1;
                        }
                    }
                    3 => {
                        let receipt = erasure.erase(&mut tx, &world.reference(), Requester::Staff(world.owner), None).await.unwrap();
                        assert_eq!(receipt.status, ErasureStatus::Completed);
                        model.retain(|_, submitted| *submitted);
                        erased = true;
                    }
                    _ => {}
                }
                tx.commit().await.unwrap();
                let submitted = model.values().filter(|submitted| **submitted).count() as i64;
                world.assert_counters((model.len() as i64 - submitted, submitted)).await;
            }
        });
    }
}

#[tokio::test]
async fn panel_add_and_submission_serialize_in_both_orders() {
    for submit_first in [true, false] {
        let world = World::new().await;
        let interviewer = world.user(4).await;
        let manager = world.user(3).await;
        let mut setup = testing::tenant_tx(&world.pool, world.org).await;
        panel::set(
            &mut setup,
            world.unit,
            world.panel(1, vec![interviewer.user_id()]),
        )
        .await
        .unwrap();
        setup.commit().await.unwrap();
        let mut first = testing::tenant_tx(&world.pool, world.org).await;
        let pid = testing::backend_pid(&mut first).await;
        let change = world.panel(1, vec![interviewer.user_id(), manager.user_id()]);
        let input = world.input(1, "race-canary".into());
        let pool = world.pool.clone();
        let (org, unit) = (world.org, world.unit);
        if submit_first {
            submission::submit(&mut first, unit, &interviewer, input)
                .await
                .unwrap();
            let mut waiting = tokio::spawn(async move {
                let mut tx = testing::tenant_tx(&pool, org).await;
                let result = panel::set(&mut tx, unit, change).await.map(|_| ());
                if result.is_ok() {
                    tx.commit().await.unwrap();
                }
                result
            });
            testing::until_waiters_on_or_done(&world.pool, pid, 1, &mut waiting).await;
            first.commit().await.unwrap();
            assert!(matches!(
                waiting.await.unwrap(),
                Err(ScorecardError::Conflict("panel.already_readable"))
            ));
            world.assert_counters((0, 1)).await;
        } else {
            panel::set(&mut first, unit, change).await.unwrap();
            let mut waiting = tokio::spawn(async move {
                let mut tx = testing::tenant_tx(&pool, org).await;
                let result = submission::submit(&mut tx, unit, &interviewer, input)
                    .await
                    .map(|_| ());
                if result.is_ok() {
                    tx.commit().await.unwrap();
                }
                result
            });
            testing::until_waiters_on_or_done(&world.pool, pid, 1, &mut waiting).await;
            first.commit().await.unwrap();
            waiting.await.unwrap().unwrap();
            world.assert_counters((1, 1)).await;
        }
    }
}

#[tokio::test]
async fn simultaneous_submissions_have_one_winner() {
    let world = World::new().await;
    let staff = world.user(4).await;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    panel::set(&mut tx, world.unit, world.panel(1, vec![staff.user_id()]))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut first = testing::tenant_tx(&world.pool, world.org).await;
    let pid = testing::backend_pid(&mut first).await;
    submission::submit(
        &mut first,
        world.unit,
        &staff,
        world.input(1, "first".into()),
    )
    .await
    .unwrap();
    let pool = world.pool.clone();
    let (org, unit, input) = (world.org, world.unit, world.input(1, "second".into()));
    let mut second = tokio::spawn(async move {
        let mut tx = testing::tenant_tx(&pool, org).await;
        let result = submission::submit(&mut tx, unit, &staff, input)
            .await
            .map(|_| ());
        if result.is_ok() {
            tx.commit().await.unwrap();
        }
        result
    });
    testing::until_waiters_on_or_done(&world.pool, pid, 1, &mut second).await;
    first.commit().await.unwrap();
    assert!(matches!(
        second.await.unwrap(),
        Err(ScorecardError::AlreadySubmitted)
    ));
    world.assert_counters((0, 1)).await;
}

#[tokio::test]
async fn erasure_serializes_with_panel_changes_and_submissions_in_both_orders() {
    for submission_writer in [true, false] {
        for writer_first in [true, false] {
            let world = World::new().await;
            let first_staff = world.user(4).await;
            let second_staff = world.user(4).await;
            let owner = world.principal(world.owner).await;
            let mut setup = testing::tenant_tx(&world.pool, world.org).await;
            panel::set(
                &mut setup,
                world.unit,
                world.panel(1, vec![first_staff.user_id()]),
            )
            .await
            .unwrap();
            setup.commit().await.unwrap();

            let erasure = Erasure::new(world.pool.clone(), testing::digest_keys());
            let reference = world.reference();
            let change = world.panel(1, vec![first_staff.user_id(), second_staff.user_id()]);
            let submission = world.input(1, "erasure-race-canary".into());
            let (org, unit, requester) = (world.org, world.unit, world.owner);
            let pool = world.pool.clone();
            let mut first = testing::tenant_tx(&world.pool, world.org).await;
            let pid = testing::backend_pid(&mut first).await;
            if writer_first {
                if submission_writer {
                    submission::submit(&mut first, unit, &first_staff, submission)
                        .await
                        .unwrap();
                } else {
                    panel::set(&mut first, unit, change).await.unwrap();
                }
                let mut waiting = tokio::spawn(async move {
                    let mut tx = testing::tenant_tx(&pool, org).await;
                    let result = erasure
                        .erase(&mut tx, &reference, Requester::Staff(requester), None)
                        .await;
                    if result.is_ok() {
                        tx.commit().await.unwrap();
                    }
                    result
                });
                testing::until_waiters_on_or_done(&world.pool, pid, 1, &mut waiting).await;
                first.commit().await.unwrap();
                assert_eq!(
                    waiting.await.unwrap().unwrap().status,
                    ErasureStatus::Completed
                );
            } else {
                let receipt = erasure
                    .erase(&mut first, &reference, Requester::Staff(requester), None)
                    .await
                    .unwrap();
                assert_eq!(receipt.status, ErasureStatus::Completed);
                let mut waiting = tokio::spawn(async move {
                    let mut tx = testing::tenant_tx(&pool, org).await;
                    let result = if submission_writer {
                        submission::submit(&mut tx, unit, &first_staff, submission)
                            .await
                            .map(|_| ())
                    } else {
                        panel::set(&mut tx, unit, change).await.map(|_| ())
                    };
                    if result.is_ok() {
                        tx.commit().await.unwrap();
                    }
                    result
                });
                testing::until_waiters_on_or_done(&world.pool, pid, 1, &mut waiting).await;
                first.commit().await.unwrap();
                assert!(matches!(
                    waiting.await.unwrap(),
                    Err(ScorecardError::Anonymized)
                ));
            }
            world
                .assert_counters((0, i64::from(submission_writer && writer_first)))
                .await;
            let mut tx = testing::tenant_tx(&world.pool, org).await;
            let erased = serde_json::to_value(
                view(&mut tx, unit, &owner, world.application)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert!(!erased.to_string().contains("erasure-race-canary"));
            assert!(erased["candidate"]["full_name"].is_null());
            let audit = testing::snapshot(&world.pool, "audit_logs").await;
            assert!(!format!("{audit:?}").contains("erasure-race-canary"));
        }
    }
}

/// The feedback metrics of the Interviews & SLA dashboard against `ReferenceNaiveAnalyticsFold`
/// (analytics spec §10). This file is one of the few that may write the scorecard rows.
mod feedback_analytics {
    use ats_core::analytics::reference::{
        Application, Candidate, FoldInput, Job, Scorecard, Stage, fold, seed, snapshot_at, units,
    };
    use ats_core::analytics::{Dashboard, DashboardRequest, Period, dashboard};
    use ats_core::db;
    use ats_core::testing::TestDatabase;
    use jiff::{Timestamp, ToSpan};
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};
    use sqlx::PgPool;
    use uuid::Uuid;

    fn instant(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    /// `(job, requested at, latency)`: the latencies sit on and around the SLA boundaries.
    fn card() -> impl Strategy<Value = (usize, Timestamp, Option<i64>)> {
        let requested = prop_oneof![
            1 => Just(instant("2026-03-01T00:00:00Z")),
            1 => Just(instant("2026-02-28T23:59:59.999999Z")),
            1 => Just(instant("2026-04-08T12:00:00Z")),
            4 => (0_i64..80 * 86_400)
                .prop_map(|s| instant("2026-02-10T00:00:00Z") + s.seconds()),
        ];
        let latency = prop_oneof![
            Just(3_600_i64),
            Just(3_601),
            Just(48 * 3_600 - 1),
            Just(48 * 3_600),
            Just(48 * 3_600 + 1),
            0_i64..20 * 86_400,
        ];
        (0_usize..3, requested, proptest::option::of(latency))
    }

    /// One application per card, so no two share a panel seat.
    fn build(cards: &[(usize, Timestamp, Option<i64>)]) -> FoldInput {
        let mut input = FoldInput {
            units: vec![Uuid::new_v4()],
            ..FoldInput::default()
        };
        let mut stages = Vec::new();
        for title in ["Job B", "Job A", "Job B"] {
            let (job, stage) = (Uuid::new_v4(), Uuid::new_v4());
            input.jobs.push(Job {
                id: job,
                unit: input.units[0],
                title: title.to_owned(),
                status: "open",
                opened_at: Some(instant("2026-01-01T00:00:00Z")),
            });
            input.stages.push(Stage {
                id: stage,
                job,
                category: "active",
                default_key: Some("applied"),
                name: None,
                position: "b".to_owned(),
                archived: false,
            });
            stages.push((job, stage));
        }
        for (job, requested_at, latency) in cards {
            let (job, stage) = stages[*job];
            let (candidate, application) = (Uuid::new_v4(), Uuid::new_v4());
            input.candidates.push(Candidate {
                id: candidate,
                unit: input.units[0],
                anonymized_at: None,
                retention_until: instant("2028-01-01T00:00:00Z"),
            });
            input.applications.push(Application {
                id: application,
                job,
                candidate,
                source: "staff",
                detail: None,
                moves: vec![(stage, instant("2026-02-01T00:00:00Z"))],
            });
            input.scorecards.push(Scorecard {
                application,
                requested_at: *requested_at,
                submitted_at: latency.map(|s| *requested_at + s.seconds()),
            });
        }
        input
    }

    async fn write_cards(pool: &PgPool, organization: Uuid, input: &FoldInput) {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(organization.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        for card in &input.scorecards {
            sqlx::query(
                "INSERT INTO scorecard_submissions (id, organization_id, business_unit_id, \
                 job_id, application_id, stage_id, interviewer_user_id, status, \
                 template_snapshot, ratings, recommendation, requested_by, requested_at, \
                 submitted_at) \
                 SELECT gen_random_uuid(), $1, business_unit_id, job_id, id, current_stage_id, \
                 (SELECT id FROM users WHERE organization_id = $1 LIMIT 1), \
                 CASE WHEN $4 IS NULL THEN 'requested' ELSE 'submitted' END, \
                 CASE WHEN $4 IS NOT NULL THEN '[]'::jsonb END, \
                 CASE WHEN $4 IS NOT NULL THEN '[]'::jsonb END, \
                 CASE WHEN $4 IS NOT NULL THEN 'yes' END, \
                 jsonb_build_object('kind', 'user', 'id', $2::uuid), $3::text::timestamptz, \
                 $4::text::timestamptz \
                 FROM applications WHERE organization_id = $1 AND id = $2",
            )
            .bind(organization)
            .bind(card.application)
            .bind(card.requested_at.to_string())
            .bind(card.submitted_at.map(|at| at.to_string()))
            .execute(&mut *tx)
            .await
            .map(|done| assert_eq!(done.rows_affected(), 1))
            .unwrap();
        }
        tx.commit().await.unwrap();
    }

    #[test]
    fn feedback_metrics_match_the_reference_fold() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (database, pool) = runtime.block_on(async {
            let database = TestDatabase::create().await;
            let pool = db::connect(&database.settings()).await.unwrap();
            db::migrate(&pool).await.unwrap();
            (database, pool)
        });
        let as_of = instant("2026-04-10T12:00:00Z");
        let mut runner = TestRunner::new(Config {
            cases: 48,
            ..Config::default()
        });
        runner
            .run(&proptest::collection::vec(card(), 0..12), |cards| {
                let input = build(&cards);
                runtime.block_on(async {
                    let scope = seed(&pool, &input).await.unwrap();
                    write_cards(&pool, scope.organization_id().as_uuid(), &input).await;
                    let mut snapshot = snapshot_at(&pool, &scope, as_of).await.unwrap();
                    let period = Period::resolve(
                        Some("2026-03-01".parse().unwrap()),
                        Some("2026-03-31".parse().unwrap()),
                        as_of,
                    )
                    .unwrap();
                    for hours in [1, 48, 336] {
                        let request = DashboardRequest {
                            dashboard: Dashboard::Interviews,
                            units: units(&input),
                            period,
                            job: None,
                            feedback_sla_hours: hours,
                        };
                        let actual = dashboard(&mut snapshot, &request).await.unwrap();
                        prop_assert_eq!(actual, fold(&input, &request, as_of));
                    }
                    snapshot.finish().await.unwrap();
                    Ok(())
                })
            })
            .unwrap();
        runtime.block_on(pool.close());
        drop(database);
    }
}
