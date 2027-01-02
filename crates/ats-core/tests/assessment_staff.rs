//! Staff invitation checks through the guarded send service.

use std::time::Duration;

use ats_core::assessments::{
    jobs::Producer,
    staff::{SendSettings, Staff, StaffError, VoidReason},
    templates::{self, TemplateError, TemplateInput, TemplateKind},
};
use ats_core::country_packs::CountryCode;
use ats_core::ids::{
    AssessmentSubmissionId, AssessmentTemplateId, BusinessUnitId, OrganizationId, UserId,
};
use ats_core::jobs::JobLanguage;
use ats_core::privacy::{
    ExportAudience,
    audit::Actor,
    export::{self, Caller, ExportFor},
    registry::{CandidateRef, ExportContext},
};
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::{self, TestDatabase, pipeline::insert_application};
use ats_core::{db, tenancy::TenantTx};
use sqlx::PgPool;
use uuid::Uuid;

const FIXTURE_ACTIVITY: &str = "2026-01-01T00:00:00Z";

struct Fixture {
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    actor: UserId,
    application: Uuid,
    job: Uuid,
    candidate: ats_core::ids::CandidateId,
    target: Uuid,
    stage: Uuid,
    transition: Uuid,
    template: AssessmentTemplateId,
    queue: Producer,
    stage_entry: testing::pipeline::TestStageEntryQueue,
    database: TestDatabase,
}

impl Fixture {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, unit) = testing::create_organization(&pool, "assessment-staff").await;
        let actor = UserId::new();
        let at = FIXTURE_ACTIVITY.parse().unwrap();
        let candidate = testing::insert_candidate(
            &pool,
            org,
            unit,
            actor,
            "Example Candidate",
            "first@example.test",
            at,
        )
        .await;
        let application = insert_application(&pool, org, unit, candidate, actor, at).await;
        let mut tx = testing::tenant_tx(&pool, org).await;
        testing::execute_plain(&mut tx, &format!(
            "UPDATE jobs SET location_country_code = 'BR' WHERE organization_id = '{org}' AND id = '{}'",
            application.job_id
        )).await;
        testing::execute_plain(&mut tx, &format!(
            "UPDATE business_units SET country_code = 'BR' WHERE organization_id = '{org}' AND id = '{unit}'"
        )).await;
        let template = templates::create(
            &mut tx,
            unit,
            CountryCode::parse("BR").unwrap(),
            TemplateKind::Disc,
            TemplateInput {
                title: "Applicants 30 or younger".into(),
                language: JobLanguage::EnUs,
                instructions: "Choose the closest answer.".into(),
                time_limit_minutes: None,
                questions: vec![],
            },
            CreatedBy::User(actor),
            at,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let queue = Producer::build(pool.clone()).await.unwrap();
        Self {
            stage_entry: testing::pipeline::stage_entry_queue(&pool).await,
            pool,
            org,
            unit,
            actor,
            application: application.application_id,
            job: application.job_id,
            candidate,
            target: application.interview_stage_id,
            stage: application.applied_stage_id,
            transition: application.transition_id,
            template: template.id,
            queue,
            database,
        }
    }

    async fn transaction(&self) -> TenantTx {
        testing::guarded_tenant_tx(&self.pool, self.org, Duration::from_secs(10)).await
    }

    fn staff(&self) -> Staff<'_> {
        Staff {
            unit: self.unit,
            principal: CreatedBy::User(self.actor),
            trace_id: None,
            queue: &self.queue,
        }
    }

    async fn send(&self, tx: &mut TenantTx) -> Result<AssessmentSubmissionId, StaffError> {
        self.staff()
            .send(
                tx,
                self.application,
                SendSettings {
                    template: self.template,
                    time_limit_minutes: None,
                    passing_score: None,
                    advance_to_stage_id: None,
                    expires_in_days: None,
                },
            )
            .await
    }

    async fn other_application(
        &self,
        at: jiff::Timestamp,
    ) -> (
        ats_core::ids::CandidateId,
        testing::pipeline::PipelineApplicationFixture,
    ) {
        let other = testing::insert_candidate(
            &self.pool,
            self.org,
            self.unit,
            self.actor,
            "Other Candidate",
            "other@example.test",
            at,
        )
        .await;
        let app = insert_application(&self.pool, self.org, self.unit, other, self.actor, at).await;
        (other, app)
    }

    async fn questionnaire(
        &self,
        tx: &mut TenantTx,
        scored: usize,
        knockouts: usize,
        language: JobLanguage,
    ) -> templates::Template {
        use templates::{ChoiceInput, QuestionInput, QuestionType};
        let questions = (0..scored + knockouts)
            .map(|index| {
                let wrong = Uuid::new_v4();
                QuestionInput {
                    id: None,
                    kind: QuestionType::SingleChoice,
                    prompt: format!("Question {index}"),
                    points: if index < scored { 1 } else { 0 },
                    options: vec![
                        ChoiceInput {
                            id: None,
                            label: "First".into(),
                            correct: index < scored,
                        },
                        ChoiceInput {
                            id: Some(wrong),
                            label: "Second".into(),
                            correct: false,
                        },
                    ],
                    disqualifying_option_ids: (index >= scored).then_some(vec![wrong]),
                }
            })
            .collect();
        templates::create(
            tx,
            self.unit,
            CountryCode::parse("BR").unwrap(),
            TemplateKind::Questionnaire,
            TemplateInput {
                title: "Skills".into(),
                language,
                instructions: "Choose one".into(),
                time_limit_minutes: None,
                questions,
            },
            CreatedBy::User(self.actor),
            jiff::Timestamp::now(),
        )
        .await
        .unwrap()
    }

    async fn effects(&self) -> (Vec<String>, Vec<String>, Option<String>) {
        (
            testing::snapshot(&self.pool, "assessment_submissions").await,
            testing::snapshot(&self.pool, "audit_logs").await,
            testing::system_scalar(
                &self.pool,
                "SELECT json_agg(t ORDER BY t.id)::text FROM underway.task t",
            )
            .await,
        )
    }

    async fn change_country(&self, tx: &mut TenantTx) {
        testing::execute_plain(tx, &format!(
            "UPDATE business_units SET country_code = 'US' WHERE organization_id = '{}' AND id = '{}'",
            self.org, self.unit
        )).await;
    }

    async fn correct(&self, tx: &mut TenantTx, email: &str) {
        let mut fields = ats_core::repo::candidates::get_for_update(tx, self.unit, self.candidate)
            .await
            .unwrap()
            .unwrap()
            .fields()
            .unwrap();
        fields.email = Some(email.into());
        ats_core::repo::candidates::update_dated(
            tx,
            &testing::digest_keys(),
            self.unit,
            self.candidate,
            &fields,
            None,
            jiff::Timestamp::now(),
        )
        .await
        .unwrap();
    }

    async fn portal(&self) -> ExportAudience {
        self.portal_for(self.candidate).await
    }

    async fn portal_for(&self, candidate: ats_core::ids::CandidateId) -> ExportAudience {
        let now = jiff::Timestamp::now();
        let (_, token) = testing::insert_portal_session(
            &self.pool,
            self.org,
            self.unit,
            candidate,
            &format!("assessment-{candidate}@ats.veytor.test"),
            now,
        )
        .await;
        ExportAudience::Candidate(
            ats_core::portal::sessions::authenticate(
                &self.pool,
                &testing::digest_keys(),
                &token,
                &ats_core::ai::ManualClock::new(now),
            )
            .await
            .unwrap()
            .unwrap(),
        )
    }

    async fn staff_audience(&self) -> ExportAudience {
        let at = jiff::Timestamp::now();
        let owner = testing::insert_user(
            &self.pool,
            self.org,
            "owner@example.test",
            ats_core::auth::OrgRole::Owner,
            None,
        )
        .await;
        let token = testing::insert_session(&self.pool, self.org, owner, at).await;
        let (_, staff) = ats_core::auth::sessions::resolve(&self.pool, &token, at)
            .await
            .unwrap()
            .unwrap();
        ExportAudience::Staff(staff.unwrap())
    }

    async fn export(
        &self,
        audience: &ExportAudience,
    ) -> Result<serde_json::Value, export::ExportError> {
        self.export_for(audience, self.candidate).await
    }

    async fn export_for(
        &self,
        audience: &ExportAudience,
        candidate: ats_core::ids::CandidateId,
    ) -> Result<serde_json::Value, export::ExportError> {
        let mut tx = self.transaction().await;
        let entries = self
            .export_in(&mut tx, audience, candidate, &ats_core::ai::SystemClock)
            .await?;
        tx.commit().await.unwrap();
        Ok(entries)
    }

    async fn export_in(
        &self,
        tx: &mut TenantTx,
        audience: &ExportAudience,
        candidate: ats_core::ids::CandidateId,
        clock: &dyn ats_core::ai::Clock,
    ) -> Result<serde_json::Value, export::ExportError> {
        let at = jiff::Timestamp::now();
        let reference = CandidateRef {
            business_unit_id: self.unit,
            candidate_id: candidate,
            at,
        };
        let actor = match audience {
            ExportAudience::Candidate(_) => Actor::Candidate(candidate),
            ExportAudience::Staff(staff) => Actor::User(staff.user_id()),
        };
        let (_, document) = export::begin(
            tx,
            &reference,
            &Caller {
                audience,
                actor,
                trace_id: None,
            },
            ExportFor::NewRequest,
            &ExportContext {
                keys: &testing::digest_keys(),
                store: None,
                clock,
                white_label_rpo: false,
                share_grant: None,
            },
        )
        .await?;
        Ok(document
            .get("assessments")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([])))
    }
}

#[tokio::test]
async fn exports_recheck_the_recipient_and_keep_only_the_authorized_candidates_shared_submission() {
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let old_portal = fixture.portal().await;
    let at = jiff::Timestamp::now();
    let staff = fixture.staff_audience().await;
    let other = testing::insert_candidate(
        &fixture.pool,
        fixture.org,
        fixture.unit,
        fixture.actor,
        "Other Candidate",
        "other@example.test",
        at,
    )
    .await;
    let app = insert_application(
        &fixture.pool,
        fixture.org,
        fixture.unit,
        other,
        fixture.actor,
        at,
    )
    .await;
    let mut tx = fixture.transaction().await;
    testing::execute_plain(&mut tx, &format!(
        "UPDATE jobs SET location_country_code = 'BR' WHERE organization_id = '{}' AND id = '{}'",
        fixture.org, app.job_id
    )).await;
    let other_id = fixture
        .staff()
        .send(
            &mut tx,
            app.application_id,
            SendSettings {
                template: fixture.template,
                time_limit_minutes: None,
                passing_score: None,
                advance_to_stage_id: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    fixture.staff().share(&mut tx, other_id).await.unwrap();
    tx.commit().await.unwrap();
    for audience in [&old_portal, &staff] {
        let entries = fixture.export(audience).await.unwrap();
        assert_eq!(entries.as_array().unwrap().len(), 1);
        assert_eq!(entries[0]["id"], id.to_string());
        assert_eq!(entries[0]["title"], "Applicants 30 or younger");
        assert!(!entries.to_string().contains(&other_id.to_string()));
    }
    let mut tx = fixture.transaction().await;
    fixture.correct(&mut tx, "second@example.test").await;
    tx.commit().await.unwrap();
    assert!(matches!(
        fixture.export(&old_portal).await,
        Err(export::ExportError::SessionEnded)
    ));
    let portal = fixture.portal().await;
    for audience in [&portal, &staff] {
        assert_eq!(
            fixture.export(audience).await.unwrap(),
            serde_json::json!([])
        );
    }
    let mut tx = fixture.transaction().await;
    fixture.staff().share(&mut tx, id).await.unwrap();
    tx.commit().await.unwrap();
    for audience in [&portal, &staff] {
        let entries = fixture.export(audience).await.unwrap();
        assert_eq!(entries.as_array().unwrap().len(), 1);
        assert_eq!(entries[0]["id"], id.to_string());
    }
}

#[tokio::test]
async fn overlapping_candidates_see_only_their_answers_and_no_single_question_result() {
    for knockout in [false, true] {
        let fixture = Fixture::new().await;
        let at = jiff::Timestamp::now();
        let (other, app) = fixture.other_application(at).await;
        let mut tx = fixture.transaction().await;
        let template = fixture
            .questionnaire(&mut tx, 1, usize::from(knockout), JobLanguage::EnUs)
            .await;
        let mut ids = Vec::new();
        for (application, target) in [
            (fixture.application, fixture.target),
            (app.application_id, app.interview_stage_id),
        ] {
            let id = fixture
                .staff()
                .send(
                    &mut tx,
                    application,
                    SendSettings {
                        template: template.id,
                        time_limit_minutes: None,
                        passing_score: Some(50),
                        advance_to_stage_id: Some(target),
                        expires_in_days: None,
                    },
                )
                .await
                .unwrap();
            ids.push(id);
            testing::execute_plain(&mut tx,&format!("UPDATE assessment_submissions SET status='started',started_at='{at}',created_at='{at}',expires_at='{at}'::timestamptz+interval '1 day',deadline_at='{at}'::timestamptz+interval '1 day',notice_version=1,notice_sha256=repeat('a',64),invitation_email='sent' WHERE organization_id='{}' AND id='{id}'",fixture.org)).await;
        }
        tx.commit().await.unwrap();
        let staff = fixture.staff_audience().await;
        let mut sections = Vec::new();
        for (index, candidate) in [fixture.candidate, other].into_iter().enumerate() {
            let id = ids[index];
            let mut answers = serde_json::Map::new();
            for question in &template.content.questions {
                let option = if question.knockout.is_some() == knockout {
                    index
                } else {
                    0
                };
                answers.insert(
                    question.id.to_string(),
                    serde_json::json!({"revision":1,"option_id":question.options[option].id}),
                );
            }
            let flagged = knockout && index == 1;
            let passed = knockout || index == 0;
            let outcome = if flagged {
                "knockout"
            } else if passed {
                "job_not_open"
            } else {
                "not_passed"
            };
            let mut tx = fixture.transaction().await;
            testing::execute_plain(&mut tx,&format!("UPDATE assessment_submissions SET status='submitted',answers='{}',answers_saved_at='{at}',finalized_at='{at}',earned_points={},total_points=1,passed={passed},knockout_flagged={flagged},progression='{outcome}' WHERE organization_id='{}' AND id='{id}'",serde_json::Value::Object(answers.clone()),usize::from(passed),fixture.org)).await;
            tx.commit().await.unwrap();
            let portal = fixture.portal_for(candidate).await;
            let mut section = fixture.export_for(&portal, candidate).await.unwrap();
            assert_eq!(
                section,
                fixture.export_for(&staff, candidate).await.unwrap()
            );
            assert_eq!(section.as_array().unwrap().len(), 1);
            assert_eq!(section[0]["id"], id.to_string());
            assert_eq!(section[0]["answers"], serde_json::Value::Object(answers));
            for field in ["earned_points", "total_points", "passed", "progression"] {
                assert!(section[0].get(field).is_none(), "{field}");
            }
            if knockout {
                assert!(section[0].get("knockout_flagged").is_none());
            }
            // The two applications have distinct identifiers. Compare all other
            // fields, retaining the question and option identifiers and order.
            let row = section[0].as_object_mut().unwrap();
            for field in ["id", "job_id", "answers"] {
                row.remove(field);
            }
            sections.push(serde_json::to_vec(&section).unwrap());
        }
        assert_eq!(sections[0], sections[1]);
    }
}

#[tokio::test]
async fn export_counts_answered_questions_and_never_exposes_the_key() {
    let fixture = Fixture::new().await;
    let portal = fixture.portal().await;
    let staff = fixture.staff_audience().await;
    for audience in [&portal, &staff] {
        assert_eq!(
            fixture.export(audience).await.unwrap(),
            serde_json::json!([])
        );
    }
    let (other, app) = fixture.other_application(jiff::Timestamp::now()).await;
    let mut tx = fixture.transaction().await;
    let template = fixture
        .questionnaire(&mut tx, 3, 2, JobLanguage::EnUs)
        .await;
    let id = fixture
        .staff()
        .send(
            &mut tx,
            fixture.application,
            SendSettings {
                template: template.id,
                time_limit_minutes: None,
                passing_score: Some(30),
                advance_to_stage_id: Some(fixture.target),
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    let parallel = fixture
        .staff()
        .send(
            &mut tx,
            app.application_id,
            SendSettings {
                template: template.id,
                time_limit_minutes: None,
                passing_score: Some(30),
                advance_to_stage_id: Some(app.interview_stage_id),
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    testing::execute_plain(&mut tx,&format!("UPDATE assessment_submissions SET status='started', started_at=now(), deadline_at=expires_at, notice_version=1, notice_sha256=repeat('a',64) WHERE organization_id='{}' AND id='{parallel}'",fixture.org)).await;
    tx.commit().await.unwrap();
    let rows = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    let saved: serde_json::Value = serde_json::from_str(
        rows.iter()
            .find(|row| row.contains(&id.to_string()))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(saved["invited_stage_id"], fixture.stage.to_string());
    assert_eq!(
        saved["invited_transition_id"],
        fixture.transition.to_string()
    );
    assert_eq!(saved["passing_score"], 30);
    assert_eq!(saved["advance_to_stage_id"], fixture.target.to_string());
    assert_eq!(
        saved["template_snapshot"],
        serde_json::to_value(&template.content).unwrap()
    );
    let before = fixture.effects().await;
    let mut tx = fixture.transaction().await;
    assert!(
        matches!(fixture.staff().send(&mut tx,fixture.application,SendSettings {
        template:template.id, time_limit_minutes:None, passing_score:Some(30),advance_to_stage_id:Some(fixture.target), expires_in_days:None
    }).await,Err(StaffError::AlreadySent(existing)) if existing == id.as_uuid())
    );
    tx.commit().await.unwrap();
    assert_eq!(fixture.effects().await, before);
    let other_portal = fixture.portal_for(other).await;
    for (scored, knockouts) in [(1, 2), (2, 1), (2, 2)] {
        let answers = template
            .content
            .questions
            .iter()
            .take(scored)
            .chain(template.content.questions.iter().skip(3).take(knockouts))
            .map(|question| {
                (
                    question.id.to_string(),
                    serde_json::json!({"revision":1,"option_id":question.options[0].id}),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        let outcome = if knockouts == 1 {
            "incomplete"
        } else {
            "job_not_open"
        };
        let passed = if knockouts == 1 { "NULL" } else { "true" };
        let mut tx = fixture.transaction().await;
        testing::execute_plain(&mut tx, &format!(
            "UPDATE assessment_submissions SET status='submitted', started_at=now(), deadline_at=expires_at,
             answers='{}', answers_saved_at=now(), finalized_at=now(), notice_version=1, notice_sha256=repeat('a',64),
             earned_points={scored}, total_points=3, passed={passed}, knockout_flagged=false,
             progression='{outcome}', invitation_email='sent' WHERE organization_id='{}' AND id='{id}'",
            serde_json::Value::Object(answers.clone()), fixture.org
        )).await;
        tx.commit().await.unwrap();
        let entries = fixture.export(&portal).await.unwrap();
        assert_eq!(entries, fixture.export(&staff).await.unwrap());
        assert_eq!(entries.as_array().unwrap().len(), 1);
        let second = fixture.export_for(&other_portal, other).await.unwrap();
        assert_eq!(second, fixture.export_for(&staff, other).await.unwrap());
        assert_eq!(second[0]["id"], parallel.to_string());
        assert_eq!(second[0]["status"], "started");
        assert_eq!(second[0]["answers"], serde_json::json!({}));
        let entry = &entries[0];
        assert_eq!(entry["answers"], serde_json::Value::Object(answers));
        assert_eq!(entry["questions"][0]["prompt"], "Question 0");
        assert_eq!(entry["questions"][0]["options"][1]["label"], "Second");
        for key in ["correct", "disqualifying_option_ids", "points", "knockout"] {
            assert!(!entry["questions"].to_string().contains(key));
        }
        for key in ["earned_points", "total_points"] {
            assert_eq!(entry.get(key).is_some(), scored > 1, "{key}");
        }
        assert_eq!(entry.get("passed").is_some(), scored > 1 && knockouts > 1);
        assert_eq!(entry.get("knockout_flagged").is_some(), knockouts > 1);
        if scored == 1 {
            assert!(entry.get("progression").is_none());
        } else {
            assert_eq!(entry["progression"], outcome);
        }
    }
    let erasure =
        ats_core::privacy::erasure::Erasure::new(fixture.pool.clone(), testing::digest_keys());
    erasure.prepare().await.unwrap();
    let mut tx = fixture.transaction().await;
    let receipt = erasure
        .erase(
            &mut tx,
            &CandidateRef {
                business_unit_id: fixture.unit,
                candidate_id: fixture.candidate,
                at: jiff::Timestamp::now(),
            },
            ats_core::privacy::erasure::Requester::Staff(fixture.actor),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        receipt.status,
        ats_core::privacy::erasure::ErasureStatus::Completed
    );
    let detail = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert!(detail.results_erased);
    assert_eq!(detail.progression.as_deref(), Some("erased"));
    assert!(
        detail.earned_points.is_none()
            && detail.total_points.is_none()
            && detail.passed.is_none()
            && detail.knockout_flagged.is_none()
    );
    assert!(
        detail
            .answers
            .0
            .get(&template.content.questions[0].id.to_string())
            .is_none()
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn automation_rejects_a_stale_transition_and_issues_once_after_return() {
    use ats_core::assessments::staff::{AutomationSend, send_automation};
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let template = fixture
        .questionnaire(&mut tx, 1, 0, JobLanguage::EnUs)
        .await;
    let latest = Uuid::new_v4();
    let run = ats_core::ids::StageAutomationRunId::new();
    for (id, from, to, day) in [
        (Uuid::new_v4(), fixture.stage, fixture.target, 2),
        (latest, fixture.target, fixture.stage, 3),
    ] {
        testing::execute_plain(&mut tx,&format!("INSERT INTO stage_transitions (id,organization_id,business_unit_id,job_id,application_id,from_stage_id,to_stage_id,moved_by,moved_at)
        VALUES ('{id}','{}','{}','{}','{}','{from}','{to}',jsonb_build_object('kind','user','id','{}'::uuid),'2026-01-0{day}T00:00:00Z')",fixture.org,fixture.unit,fixture.job,fixture.application,fixture.actor)).await;
    }
    testing::execute_plain(&mut tx,&format!("UPDATE applications SET stage_entered_at='2026-01-03T00:00:00Z' WHERE organization_id='{}' AND id='{}'",fixture.org,fixture.application)).await;
    testing::execute_plain(&mut tx,&format!("INSERT INTO stage_automation_runs (id,organization_id,business_unit_id,application_id,transition_id,automation_id,automation_json)
        VALUES ('{run}','{}','{}','{}','{latest}',gen_random_uuid(),jsonb_build_object('type','send_assessment','id',gen_random_uuid(),'template_id','{}'))",fixture.org,fixture.unit,fixture.application,template.id)).await;
    tx.commit().await.unwrap();
    let request = |transition| AutomationSend {
        unit: fixture.unit,
        application: fixture.application,
        run,
        transition,
        settings: SendSettings {
            template: template.id,
            time_limit_minutes: None,
            passing_score: Some(80),
            advance_to_stage_id: Some(fixture.target),
            expires_in_days: None,
        },
    };
    let before = fixture.effects().await;
    let mut tx = fixture.transaction().await;
    for stale in [Uuid::new_v4(), fixture.transition] {
        assert!(matches!(
            send_automation(&mut tx, &fixture.queue, request(stale)).await,
            Err(StaffError::NotFound)
        ));
    }
    tx.commit().await.unwrap();
    assert_eq!(fixture.effects().await, before);
    let mut tx = fixture.transaction().await;
    let id = send_automation(&mut tx, &fixture.queue, request(latest))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (rows, audit, queue) = fixture.effects().await;
    let saved: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(saved["automation_run_id"], run.to_string());
    assert_eq!(saved["invited_stage_id"], fixture.stage.to_string());
    assert_eq!(saved["invited_transition_id"], latest.to_string());
    assert_eq!(saved["passing_score"], 80);
    assert_eq!(saved["advance_to_stage_id"], fixture.target.to_string());
    assert_eq!(
        audit
            .iter()
            .filter(|row| row.contains("assessment.sent") && row.contains(&id.to_string()))
            .count(),
        1
    );
    let jobs: serde_json::Value = serde_json::from_str(queue.as_ref().unwrap()).unwrap();
    assert_eq!(jobs.as_array().unwrap().len(), 1);
    assert!(jobs.to_string().contains(&id.to_string()));
    let mut tx = fixture.transaction().await;
    assert!(
        matches!(send_automation(&mut tx,&fixture.queue,request(latest)).await,Err(StaffError::AlreadySent(existing)) if existing==id.as_uuid())
    );
    tx.commit().await.unwrap();
    assert_eq!(fixture.effects().await, (rows, audit, queue));
}

#[tokio::test]
async fn send_and_resend_report_the_exact_guardrail_field_in_both_languages() {
    use ats_core::assessments::staff::{AutomationSend, send_automation};
    let fixture = Fixture::new().await;
    for language in [JobLanguage::EnUs, JobLanguage::PtBr] {
        let mut tx = fixture.transaction().await;
        let template = fixture.questionnaire(&mut tx, 1, 0, language).await;
        let settings = || SendSettings {
            template: template.id,
            time_limit_minutes: None,
            passing_score: None,
            advance_to_stage_id: None,
            expires_in_days: None,
        };
        let automatic = || AutomationSend {
            unit: fixture.unit,
            application: fixture.application,
            run: ats_core::ids::StageAutomationRunId::new(),
            transition: fixture.transition,
            settings: settings(),
        };
        let id = fixture
            .staff()
            .send(&mut tx, fixture.application, settings())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        use ats_core::country_packs::{CountryPackRegistry, job_rules};
        let baseline = CountryPackRegistry::baseline_job_rules();
        let generic = CountryPackRegistry::packs()
            .iter()
            .find(|p| p.id() == baseline.pack)
            .unwrap();
        let us = CountryPackRegistry::for_country(CountryCode::parse("US").unwrap());
        // Simulate a new phrase for an existing rule after saving and issuing.
        let mut files = *generic.job_rule_files();
        let mut phrases = files.phrases.to_vec();
        let english = phrases
            .iter_mut()
            .find(|(lang, _)| *lang == JobLanguage::EnUs)
            .unwrap();
        english.1.text = Box::leak(
            format!("{}\ngeneric.knockout.age\tSkills\n", english.1.text).into_boxed_str(),
        );
        files.phrases = Box::leak(phrases.into_boxed_slice());
        let updated = job_rules::parse(generic.id(), &files, None);
        let before = fixture.effects().await;
        let mut tx = fixture.transaction().await;
        ats_core::jobs::guardrail::with_additional_text_rules(updated, async {
            let send = fixture
                .staff()
                .send(&mut tx, fixture.application, settings())
                .await
                .map(|_| ());
            let resend = fixture.staff().resend(&mut tx, id, None).await.map(|_| ());
            let automation = send_automation(&mut tx, &fixture.queue, automatic())
                .await
                .map(|_| ());
            for result in [send, resend, automation] {
                let Err(StaffError::Template(TemplateError::Blocked(findings))) = result else {
                    panic!("updated rules must block send and resend")
                };
                assert!(
                    findings
                        .iter()
                        .any(|f| f.pointer == "/title" && f.rule_id == "generic.knockout.age")
                );
            }
        })
        .await;
        tx.commit().await.unwrap();
        assert_eq!(fixture.effects().await, before);
        // Use each pack's committed vectors, independent of the template label.
        for (pack, rule) in [
            (*generic, "generic.knockout.age"),
            (us, "us.knockout.disability"),
        ] {
            for &vector_language in JobLanguage::ALL {
                let phrase = job_rules::vectors(
                    pack.job_rule_files(),
                    vector_language,
                    pack.job_rules(),
                    baseline,
                )
                .into_iter()
                .find(|v| v.expected == Some(rule))
                .unwrap()
                .text;
                for pointer in [
                    "/title",
                    "/instructions",
                    "/questions/0/prompt",
                    "/questions/0/options/1/label",
                ] {
                    let mut content = template.content.clone();
                    match pointer {
                        "/title" => content.title = phrase.clone(),
                        "/instructions" => content.instructions = phrase.clone(),
                        "/questions/0/prompt" => content.questions[0].prompt = phrase.clone(),
                        _ => content.questions[0].options[1].label = phrase.clone(),
                    }
                    let mut tx = fixture.transaction().await;
                    let country = if rule.starts_with("us.") { "US" } else { "BR" };
                    testing::execute_plain(&mut tx,&format!("UPDATE jobs SET location_country_code='{country}' WHERE organization_id='{}' AND id='{}'",fixture.org,fixture.job)).await;
                    testing::execute_plain(&mut tx,&format!("UPDATE assessment_templates SET title='{}', instructions='{}', questions='{}' WHERE organization_id='{}' AND id='{}'",content.title,content.instructions,serde_json::to_string(&content.questions).unwrap(),fixture.org,template.id)).await;
                    testing::execute_plain(&mut tx,&format!("UPDATE assessment_submissions SET template_snapshot='{}' WHERE organization_id='{}' AND id='{id}'",serde_json::to_string(&content).unwrap(),fixture.org)).await;
                    tx.commit().await.unwrap();
                    let before = fixture.effects().await;
                    let mut tx = fixture.transaction().await;
                    assert!(
                        templates::get(&mut tx, fixture.unit, template.id)
                            .await
                            .unwrap()
                            .is_some()
                    );
                    for result in [
                        fixture
                            .staff()
                            .send(&mut tx, fixture.application, settings())
                            .await
                            .map(|_| ()),
                        fixture.staff().resend(&mut tx, id, None).await.map(|_| ()),
                        send_automation(&mut tx, &fixture.queue, automatic())
                            .await
                            .map(|_| ()),
                    ] {
                        let Err(StaffError::Template(TemplateError::Blocked(findings))) = result
                        else {
                            panic!("missing guardrail at {pointer} for {rule}")
                        };
                        assert!(
                            findings
                                .iter()
                                .any(|f| f.pointer == pointer && f.rule_id == rule),
                            "{findings:?}"
                        );
                    }
                    tx.commit().await.unwrap();
                    assert_eq!(fixture.effects().await, before);
                }
            }
        }
        let mut tx = fixture.transaction().await;
        testing::execute_plain(
            &mut tx,
            &format!(
                "UPDATE jobs SET location_country_code='BR' WHERE organization_id='{}' AND id='{}'",
                fixture.org, fixture.job
            ),
        )
        .await;
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn progression_rejects_unscored_templates_and_ineligible_targets_without_side_effects() {
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let scored = fixture
        .questionnaire(&mut tx, 1, 0, JobLanguage::EnUs)
        .await;
    let unscored = fixture
        .questionnaire(&mut tx, 0, 1, JobLanguage::EnUs)
        .await;
    let job = testing::pipeline::insert_job(&fixture.pool, fixture.org, fixture.unit).await;
    let other = Uuid::new_v4();
    testing::execute_plain(&mut tx,&format!("INSERT INTO pipeline_stages(id,organization_id,business_unit_id,job_id,category,default_key,position,created_at,updated_at) VALUES ('{other}','{}','{}','{job}','active','applied','C',now(),now())",fixture.org,fixture.unit)).await;
    let mut targets = vec![fixture.stage, other, Uuid::new_v4()];
    for key in ["hired", "rejected", "screening"] {
        let stage:Uuid=testing::system_scalar(&fixture.pool,&format!("SELECT id::text FROM pipeline_stages WHERE organization_id='{}' AND job_id='{}' AND default_key='{key}'",fixture.org,fixture.job)).await.unwrap().parse().unwrap();
        if key == "screening" {
            testing::execute_plain(&mut tx,&format!("UPDATE applications SET current_stage_id='{stage}' WHERE organization_id='{}' AND id='{}'",fixture.org,fixture.application)).await;
        }
        targets.push(stage);
    }
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE pipeline_stages SET archived_at=now() WHERE organization_id='{}' AND id='{}'",
            fixture.org, fixture.target
        ),
    )
    .await;
    tx.commit().await.unwrap();
    targets.push(fixture.target);
    let before = fixture.effects().await;
    let mut tx = fixture.transaction().await;
    let settings = |template, target| SendSettings {
        template,
        time_limit_minutes: None,
        passing_score: Some(75),
        advance_to_stage_id: Some(target),
        expires_in_days: None,
    };
    for template in [fixture.template, unscored.id] {
        assert!(matches!(
            fixture
                .staff()
                .send(
                    &mut tx,
                    fixture.application,
                    settings(template, fixture.target)
                )
                .await,
            Err(StaffError::Invalid(
                "/passing_score",
                "assessment.no_passing_score"
            ))
        ));
    }
    for target in targets {
        assert!(matches!(
            fixture
                .staff()
                .send(&mut tx, fixture.application, settings(scored.id, target))
                .await,
            Err(StaffError::Invalid(
                "/advance_to_stage_id",
                "assessment.target_not_forward"
            ))
        ));
    }
    tx.commit().await.unwrap();
    assert_eq!(fixture.effects().await, before);
}

#[tokio::test]
async fn invitation_recovery_uses_the_producers_issuance_check() {
    use ats_core::assessments::delivery::{Delivery, Route};
    use ats_core::queue::{AssessmentFinalization, AssessmentInvitation, AssessmentQueue};
    use std::{future::Future, pin::Pin, sync::Mutex};
    type ResultFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, db::DbError>> + Send + 'a>>;
    struct Queue {
        expected: AssessmentInvitation,
        issued: Mutex<Vec<AssessmentInvitation>>,
    }
    impl AssessmentQueue for Queue {
        fn recovery_eligible<'a>(
            &'a self,
            _: &'a mut sqlx::PgConnection,
            job: AssessmentInvitation,
        ) -> ResultFuture<'a, bool> {
            Box::pin(async move {
                assert_eq!(job, self.expected);
                Ok(self.issued.lock().unwrap().is_empty())
            })
        }
        fn invite<'a>(
            &'a self,
            _: &'a mut sqlx::PgConnection,
            job: AssessmentInvitation,
        ) -> ResultFuture<'a, ()> {
            Box::pin(async move {
                self.issued.lock().unwrap().push(job);
                Ok(())
            })
        }
        fn finalize<'a>(
            &'a self,
            _: &'a mut sqlx::PgConnection,
            _: AssessmentFinalization,
            _: jiff::Timestamp,
        ) -> ResultFuture<'a, ()> {
            unreachable!("invitation recovery cannot enqueue finalization")
        }
    }
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE assessment_submissions SET updated_at = now() - interval '20 minutes'
         WHERE organization_id = '{}' AND id = '{id}'",
            fixture.org
        ),
    )
    .await;
    tx.commit().await.unwrap();
    let queue = Queue {
        expected: AssessmentInvitation {
            organization_id: fixture.org.as_uuid(),
            submission_id: id.as_uuid(),
            signing_generation: 1,
            link_version: 1,
        },
        issued: Mutex::new(vec![]),
    };
    let key = ats_core::assessments::credential::AssessmentLinkKey::parse(&"A".repeat(43)).unwrap();
    let route = Route::for_test(
        "test-account",
        "sender@example.test",
        std::sync::Arc::new(ats_core::email::RecordingEmailSender::new()),
    );
    let delivery = Delivery {
        pool: &fixture.pool,
        key: Some(&key),
        origin: "https://example.test",
        route: &route,
    };
    // Run the service under a role that can see the tenant rows but has no
    // grants on Underway. The legacy layout still has a live task.
    let role = format!("assessment_recovery_{}", Uuid::new_v4().simple());
    let admin = &fixture.pool;
    for statement in [
        format!("CREATE ROLE {role} NOLOGIN NOBYPASSRLS"),
        format!("GRANT {role} TO CURRENT_USER"),
        format!("GRANT SELECT, UPDATE ON candidates, assessment_submissions TO {role}"),
        format!("GRANT USAGE ON SCHEMA underway TO {role}"),
    ] {
        testing::system_execute(admin, &statement).await;
    }
    let pool = PgPool::connect_with(
        fixture
            .database
            .connect_options()
            .options([("role", &role)]),
    )
    .await
    .unwrap();
    let delivery = Delivery {
        pool: &pool,
        ..delivery
    };
    let denied = sqlx::query_scalar::<_, bool>("SELECT has_table_privilege('underway.task', 'SELECT') OR has_table_privilege('underway.task_attempt', 'SELECT')")
        .fetch_one(&pool).await;
    let first = delivery.recover(fixture.org, &queue).await;
    let second = delivery.recover(fixture.org, &queue).await;
    pool.close().await;
    testing::system_execute(admin, &format!("DROP OWNED BY {role}")).await;
    testing::system_execute(admin, &format!("DROP ROLE {role}")).await;
    assert!(!denied.unwrap());
    assert_eq!(first.unwrap(), 1);
    assert_eq!(second.unwrap(), 0);
    assert_eq!(*queue.issued.lock().unwrap(), [queue.expected]);
}

#[tokio::test]
async fn recovery_requeues_the_original_issuance_only_after_its_job_is_lost() {
    use ats_core::assessments::delivery::{Delivery, Route};
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE assessment_submissions SET updated_at = now() - interval '20 minutes'
         WHERE organization_id='{}' AND id='{id}'",
            fixture.org
        ),
    )
    .await;
    tx.commit().await.unwrap();
    let key = ats_core::assessments::credential::AssessmentLinkKey::parse(&"A".repeat(43)).unwrap();
    let route = Route::for_test(
        "test-account",
        "sender@example.test",
        std::sync::Arc::new(ats_core::email::RecordingEmailSender::new()),
    );
    let delivery = Delivery {
        pool: &fixture.pool,
        key: Some(&key),
        origin: "https://example.test",
        route: &route,
    };
    assert_eq!(
        delivery.recover(fixture.org, &fixture.queue).await.unwrap(),
        0
    );
    testing::system_execute(
        &fixture.pool,
        "DELETE FROM underway.task WHERE task_queue_name = 'assessments.invitation_email'",
    )
    .await;
    assert_eq!(
        delivery.recover(fixture.org, &fixture.queue).await.unwrap(),
        1
    );
    assert_eq!(
        delivery.recover(fixture.org, &fixture.queue).await.unwrap(),
        0
    );
    let task = testing::system_scalar(&fixture.pool, "SELECT input::text FROM underway.task")
        .await
        .unwrap();
    let task: serde_json::Value = serde_json::from_str(&task).unwrap();
    assert_eq!(task["step_input"]["submission_id"], id.to_string());
    assert_eq!(task["step_input"]["link_version"], 1);
    assert_eq!(task["step_input"]["signing_generation"], 1);
    assert_eq!(
        task["step_input"]["organization_id"],
        fixture.org.to_string()
    );
}

#[tokio::test]
async fn recovery_goes_on_past_a_row_whose_queue_fails() {
    use ats_core::assessments::delivery::{Delivery, Route};
    use ats_core::queue::{AssessmentFinalization, AssessmentInvitation, AssessmentQueue};
    use std::{future::Future, pin::Pin};
    type ResultFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, db::DbError>> + Send + 'a>>;
    /// Enqueues and then fails for one submission, so its task must roll back.
    struct Failing<'q> {
        inner: &'q dyn AssessmentQueue,
        submission: Uuid,
    }
    impl AssessmentQueue for Failing<'_> {
        fn recovery_eligible<'a>(
            &'a self,
            connection: &'a mut sqlx::PgConnection,
            job: AssessmentInvitation,
        ) -> ResultFuture<'a, bool> {
            self.inner.recovery_eligible(connection, job)
        }
        fn invite<'a>(
            &'a self,
            connection: &'a mut sqlx::PgConnection,
            job: AssessmentInvitation,
        ) -> ResultFuture<'a, ()> {
            Box::pin(async move {
                self.inner.invite(connection, job).await?;
                if job.submission_id == self.submission {
                    return Err(db::DbError::Query("queue refused".into()));
                }
                Ok(())
            })
        }
        fn finalize<'a>(
            &'a self,
            _: &'a mut sqlx::PgConnection,
            _: AssessmentFinalization,
            _: jiff::Timestamp,
        ) -> ResultFuture<'a, ()> {
            unreachable!("invitation recovery cannot enqueue finalization")
        }
    }
    let fixture = Fixture::new().await;
    let (_, other) = fixture.other_application(jiff::Timestamp::now()).await;
    let mut tx = fixture.transaction().await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE jobs SET location_country_code = 'BR' WHERE organization_id = '{}' AND id = '{}'",
            fixture.org, other.job_id
        ),
    )
    .await;
    let first = fixture.send(&mut tx).await.unwrap();
    let second = fixture
        .staff()
        .send(
            &mut tx,
            other.application_id,
            SendSettings {
                template: fixture.template,
                time_limit_minutes: None,
                passing_score: None,
                advance_to_stage_id: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE assessment_submissions SET updated_at = now() - interval '20 minutes'
         WHERE organization_id = '{}'",
            fixture.org
        ),
    )
    .await;
    tx.commit().await.unwrap();
    testing::system_execute(
        &fixture.pool,
        "DELETE FROM underway.task WHERE task_queue_name = 'assessments.invitation_email'",
    )
    .await;
    let mut issued = [first.as_uuid(), second.as_uuid()];
    issued.sort();
    let [lower, later] = issued;
    let key = ats_core::assessments::credential::AssessmentLinkKey::parse(&"A".repeat(43)).unwrap();
    let route = Route::for_test(
        "test-account",
        "sender@example.test",
        std::sync::Arc::new(ats_core::email::RecordingEmailSender::new()),
    );
    let delivery = Delivery {
        pool: &fixture.pool,
        key: Some(&key),
        origin: "https://example.test",
        route: &route,
    };
    let queued = async || {
        testing::system_scalar(
            &fixture.pool,
            "SELECT coalesce(string_agg(input->'step_input'->>'submission_id', ','), '')
             FROM underway.task WHERE task_queue_name = 'assessments.invitation_email'",
        )
        .await
        .unwrap()
    };
    let untouched = format!(
        "SELECT concat_ws('|', invitation_email, attempts, link_version, updated_at)
         FROM assessment_submissions WHERE organization_id = '{}' AND id = '{lower}'",
        fixture.org
    );
    let before = testing::system_scalar(&fixture.pool, &untouched).await;
    let failing = Failing {
        inner: &fixture.queue,
        submission: lower,
    };

    assert!(delivery.recover(fixture.org, &failing).await.is_err());
    assert_eq!(queued().await, later.to_string());
    assert_eq!(
        testing::system_scalar(&fixture.pool, &untouched).await,
        before
    );

    assert_eq!(
        delivery.recover(fixture.org, &fixture.queue).await.unwrap(),
        1
    );
    let mut all: Vec<_> = queued().await.split(',').map(str::to_owned).collect();
    all.sort();
    assert_eq!(all, [lower.to_string(), later.to_string()]);
}

/// Two sent invitations of one organization, in the order of their IDs.
async fn two_invitations(fixture: &Fixture) -> [Uuid; 2] {
    let (_, other) = fixture.other_application(jiff::Timestamp::now()).await;
    let mut tx = fixture.transaction().await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE jobs SET location_country_code = 'BR' WHERE organization_id = '{}' AND id = '{}'",
            fixture.org, other.job_id
        ),
    )
    .await;
    let first = fixture.send(&mut tx).await.unwrap();
    let second = fixture
        .staff()
        .send(
            &mut tx,
            other.application_id,
            SendSettings {
                template: fixture.template,
                time_limit_minutes: None,
                passing_score: None,
                advance_to_stage_id: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut issued = [first.as_uuid(), second.as_uuid()];
    issued.sort();
    issued
}

async fn set_column(fixture: &Fixture, id: Uuid, column: &str, ago: &str) {
    let mut tx = fixture.transaction().await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE assessment_submissions SET {column} = now() - interval '{ago}'
             WHERE organization_id = '{}' AND id = '{id}'",
            fixture.org
        ),
    )
    .await;
    tx.commit().await.unwrap();
}

/// Makes every change to one submission fail until the trigger is dropped.
async fn refuse_changes_to(fixture: &Fixture, id: Uuid) {
    testing::system_execute(
        &fixture.pool,
        "CREATE FUNCTION public.test_refuse_change() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'refused'; END $$",
    )
    .await;
    let mut tx = fixture.transaction().await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "CREATE TRIGGER test_refuse_change BEFORE UPDATE ON assessment_submissions
             FOR EACH ROW WHEN (OLD.id = '{id}') EXECUTE FUNCTION public.test_refuse_change()"
        ),
    )
    .await;
    tx.commit().await.unwrap();
}

async fn submission_status(fixture: &Fixture, id: Uuid) -> String {
    testing::system_scalar(
        &fixture.pool,
        &format!(
            "SELECT status FROM assessment_submissions
             WHERE organization_id = '{}' AND id = '{id}'",
            fixture.org
        ),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn sweep_goes_on_past_the_oldest_row_when_it_fails() {
    use ats_core::assessments::{jobs, paging::Pace};
    let fixture = Fixture::new().await;
    // The older cutoff belongs to the higher ID, so the order is by cutoff.
    let [newer, older] = two_invitations(&fixture).await;
    set_column(&fixture, older, "expires_at", "2 hours").await;
    set_column(&fixture, newer, "expires_at", "1 hour").await;
    refuse_changes_to(&fixture, older).await;
    let pace = Pace {
        page: 1,
        ..Pace::default()
    };
    let timeout = Duration::from_secs(5);
    let mut cursor = None;

    assert!(
        jobs::sweep_from(
            &fixture.pool,
            fixture.org,
            timeout,
            Some(&fixture.stage_entry),
            pace,
            &mut cursor
        )
        .await
        .is_err()
    );
    assert_eq!(submission_status(&fixture, older).await, "invited");
    assert_eq!(submission_status(&fixture, newer).await, "expired");

    testing::system_execute(
        &fixture.pool,
        "DROP FUNCTION public.test_refuse_change() CASCADE",
    )
    .await;
    jobs::sweep_from(
        &fixture.pool,
        fixture.org,
        timeout,
        Some(&fixture.stage_entry),
        pace,
        &mut cursor,
    )
    .await
    .unwrap();
    assert_eq!(submission_status(&fixture, older).await, "expired");
    let closed = fixture.effects().await;
    jobs::sweep_from(
        &fixture.pool,
        fixture.org,
        timeout,
        Some(&fixture.stage_entry),
        pace,
        &mut cursor,
    )
    .await
    .unwrap();
    assert_eq!(fixture.effects().await, closed);
}

#[tokio::test]
async fn sweep_out_of_time_continues_with_the_next_row() {
    use ats_core::assessments::{jobs, paging::Pace};
    let fixture = Fixture::new().await;
    let [newer, older] = two_invitations(&fixture).await;
    set_column(&fixture, older, "expires_at", "2 hours").await;
    set_column(&fixture, newer, "expires_at", "1 hour").await;
    refuse_changes_to(&fixture, older).await;
    let pace = Pace {
        budget: Duration::ZERO,
        ..Pace::default()
    };
    let timeout = Duration::from_secs(5);
    let mut cursor = None;

    assert!(
        jobs::sweep_from(
            &fixture.pool,
            fixture.org,
            timeout,
            Some(&fixture.stage_entry),
            pace,
            &mut cursor
        )
        .await
        .is_err()
    );
    assert_eq!(submission_status(&fixture, newer).await, "invited");
    jobs::sweep_from(
        &fixture.pool,
        fixture.org,
        timeout,
        Some(&fixture.stage_entry),
        pace,
        &mut cursor,
    )
    .await
    .unwrap();
    assert_eq!(submission_status(&fixture, newer).await, "expired");
    assert_eq!(submission_status(&fixture, older).await, "invited");
}

#[tokio::test]
async fn recovery_goes_on_past_a_row_that_stays_due() {
    use ats_core::assessments::{
        delivery::{Delivery, Route},
        paging::Pace,
    };
    let fixture = Fixture::new().await;
    let [newer, older] = two_invitations(&fixture).await;
    set_column(&fixture, older, "updated_at", "2 hours").await;
    set_column(&fixture, newer, "updated_at", "1 hour").await;
    // The older task is still queued, so recovery leaves that row due without an error.
    testing::system_execute(
        &fixture.pool,
        &format!(
            "DELETE FROM underway.task WHERE task_queue_name = 'assessments.invitation_email'
             AND input->'step_input'->>'submission_id' = '{newer}'"
        ),
    )
    .await;
    let key = ats_core::assessments::credential::AssessmentLinkKey::parse(&"A".repeat(43)).unwrap();
    let route = Route::for_test(
        "test-account",
        "sender@example.test",
        std::sync::Arc::new(ats_core::email::RecordingEmailSender::new()),
    );
    let delivery = Delivery {
        pool: &fixture.pool,
        key: Some(&key),
        origin: "https://example.test",
        route: &route,
    };
    let pace = Pace {
        page: 1,
        budget: Duration::ZERO,
    };
    let mut cursor = None;
    let mut requeued = Vec::new();
    for _ in 0..2 {
        requeued.push(
            delivery
                .recover_from(fixture.org, &fixture.queue, pace, &mut cursor)
                .await
                .unwrap(),
        );
    }
    assert_eq!(requeued, [0, 1]);
}

#[tokio::test]
async fn erasure_scrubs_a_claimed_attempt_and_leaves_another_candidates_delivery_untouched() {
    use ats_core::privacy::erasure::{Erasure, ErasureStatus, Requester};
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    testing::execute_plain(&mut tx, &format!(
        "UPDATE assessment_submissions SET status='started', started_at=now(), deadline_at=expires_at,
         answers='{{\"block\":{{\"revision\":1,\"most\":\"canary\",\"least\":\"b\"}}}}',
         answers_saved_at=now(), notice_version=1, notice_sha256=repeat('a',64),
         invitation_email='sending', claimed_until=now()+interval '1 minute', claim_token=gen_random_uuid(),
         frozen_delivery='{{\"recipient\":\"first@example.test\"}}'
         WHERE organization_id='{}' AND id='{id}'", fixture.org
    )).await;
    tx.commit().await.unwrap();
    let at = jiff::Timestamp::now();
    let unit = testing::create_business_unit(&fixture.pool, fixture.org, "Other unit").await;
    let foreign = testing::create_organization(&fixture.pool, "other-organization").await;
    let mut controls = Vec::new();
    for (index, (org, unit)) in [(fixture.org, fixture.unit), (fixture.org, unit), foreign]
        .into_iter()
        .enumerate()
    {
        let email = format!("other{index}@example.test");
        let candidate = testing::insert_candidate(
            &fixture.pool,
            org,
            unit,
            fixture.actor,
            "Other Candidate",
            &email,
            at,
        )
        .await;
        let app = insert_application(&fixture.pool, org, unit, candidate, fixture.actor, at).await;
        let mut tx = testing::tenant_tx(&fixture.pool, org).await;
        let template = templates::create(
            &mut tx,
            unit,
            CountryCode::parse("BR").unwrap(),
            TemplateKind::Disc,
            TemplateInput {
                title: "Control".into(),
                language: JobLanguage::EnUs,
                instructions: "Choose one".into(),
                time_limit_minutes: None,
                questions: vec![],
            },
            CreatedBy::User(fixture.actor),
            at,
        )
        .await
        .unwrap();
        let other = Staff {
            unit,
            ..fixture.staff()
        }
        .send(
            &mut tx,
            app.application_id,
            SendSettings {
                template: template.id,
                time_limit_minutes: None,
                passing_score: None,
                advance_to_stage_id: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
        testing::execute_plain(&mut tx,&format!("UPDATE assessment_submissions SET status='started',started_at=now(),deadline_at=expires_at,
            answers=jsonb_build_object('b01',jsonb_build_object('revision',1,'most','control{index}','least','b01s2')),
            answers_saved_at=now()-interval '{index} seconds',notice_version=1,notice_sha256=repeat('a',64),
            invitation_email='sending',attempts=1,claimed_until=now()+interval '1 minute',claim_token=gen_random_uuid(),
            frozen_delivery=jsonb_build_object('recipient','{email}' ) WHERE organization_id='{org}' AND id='{other}'")).await;
        tx.commit().await.unwrap();
        controls.push(other);
    }
    let before = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    let erasure = Erasure::new(fixture.pool.clone(), testing::digest_keys());
    erasure.prepare().await.unwrap();
    let mut tx = fixture.transaction().await;
    let reference = CandidateRef {
        business_unit_id: fixture.unit,
        candidate_id: fixture.candidate,
        at,
    };
    let (receipt, executed) = testing::erasure::trace_assessment_update(erasure.erase(
        &mut tx,
        &reference,
        Requester::Staff(fixture.actor),
        None,
    ))
    .await;
    let receipt = receipt.unwrap();
    let [(sql, bindings)] = executed.as_slice() else {
        panic!("expected one assessment erasure update")
    };
    assert!(sql.starts_with("UPDATE assessment_submissions"));
    assert!(sql.contains(
        "WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3"
    ));
    assert_eq!(
        *bindings,
        [
            fixture.org.as_uuid(),
            fixture.unit.as_uuid(),
            fixture.candidate.as_uuid()
        ]
    );
    assert_eq!(receipt.status, ErasureStatus::Completed);
    tx.commit().await.unwrap();
    let after = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    for other in controls {
        let row = before
            .iter()
            .find(|entry| entry.contains(&other.to_string()))
            .unwrap();
        assert!(after.contains(row));
    }
    let erased = after
        .iter()
        .find(|entry| entry.contains(&id.to_string()))
        .unwrap();
    let row: serde_json::Value = serde_json::from_str(erased).unwrap();
    assert_eq!(row["cancel_reason"], "candidate_erased");
    assert_eq!(row["answers"], serde_json::json!({}));
    assert_eq!(row["invitation_email"], "failed");
    for field in [
        "recipient_email_sha256",
        "answers_saved_at",
        "claim_token",
        "claimed_until",
        "frozen_delivery",
    ] {
        assert!(row[field].is_null(), "{field}");
    }
    assert!(!erased.contains("canary"));
    assert!(!row["results_erased_at"].is_null());
}

proptest::proptest! {
    #![proptest_config(proptest::test_runner::Config::with_cases(24))]
    #[test]
    fn foreign_staff_operations_cannot_reach_a_submission_even_without_rls(
        identities in proptest::collection::vec((proptest::prelude::any::<u128>(), proptest::prelude::any::<u128>()), 1..=6)
    ) {
        tokio::runtime::Runtime::new().unwrap().block_on(check_foreign_staff(identities));
    }
}

async fn check_foreign_staff(identities: Vec<(u128, u128)>) {
    use ats_core::assessments::staff;
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let before = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    let (org, unit) = testing::create_organization(&fixture.pool, "foreign-assessments").await;
    let mut scopes = vec![(org, fixture.unit), (fixture.org, unit)];
    for (org, unit) in identities {
        let org = OrganizationId::from_uuid(Uuid::from_u128(org));
        let unit = BusinessUnitId::from_uuid(Uuid::from_u128(unit));
        if org != fixture.org && unit != fixture.unit {
            scopes.extend([(org, fixture.unit), (fixture.org, unit)]);
        }
    }
    for (org, unit) in scopes {
        let mut tx = testing::tenant_tx_without_row_level_security(&fixture.pool, org).await;
        let foreign = Staff {
            unit,
            ..fixture.staff()
        };
        assert!(matches!(
            staff::detail(&mut tx, unit, id).await,
            Err(StaffError::NotFound)
        ));
        assert!(matches!(
            staff::read(&mut tx, unit, Some(fixture.application), None).await,
            Err(StaffError::NotFound)
        ));
        assert!(matches!(
            foreign.resend(&mut tx, id, None).await,
            Err(StaffError::NotFound)
        ));
        assert!(matches!(
            foreign.cancel(&mut tx, id).await,
            Err(StaffError::NotFound)
        ));
        assert!(matches!(
            foreign.share(&mut tx, id).await,
            Err(StaffError::NotFound)
        ));
        assert!(matches!(
            foreign.void(&mut tx, id, VoidReason::Other).await,
            Err(StaffError::NotFound)
        ));
        assert!(matches!(
            foreign
                .send(
                    &mut tx,
                    fixture.application,
                    SendSettings {
                        template: fixture.template,
                        time_limit_minutes: None,
                        passing_score: None,
                        advance_to_stage_id: None,
                        expires_in_days: None,
                    }
                )
                .await,
            Err(StaffError::NotFound)
        ));
        tx.commit().await.unwrap();
    }
    assert_eq!(
        testing::snapshot(&fixture.pool, "assessment_submissions").await,
        before
    );
}

#[tokio::test]
async fn changed_link_key_cannot_reuse_a_frozen_invitation() {
    use ats_core::assessments::{
        credential::AssessmentLinkKey,
        delivery::{Delivery, Outcome, Route},
    };
    use ats_core::email::{BoxFuture, EmailError, EmailSender, OutboundEmail, SentEmail};
    #[derive(Default)]
    struct Provider {
        accepted: std::sync::Mutex<Vec<OutboundEmail>>,
        attempts: AtomicUsize,
    }
    impl EmailSender for Provider {
        fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
            Box::pin(async move {
                self.attempts.fetch_add(1, Ordering::SeqCst);
                let mut accepted = self.accepted.lock().unwrap();
                if let Some(previous) = accepted.iter().find(|sent| {
                    sent.idempotency_key().as_str() == email.idempotency_key().as_str()
                }) {
                    assert_eq!(previous.text_body(), email.text_body());
                    assert_eq!(previous.message_id(), email.message_id());
                    assert_eq!(previous.subject(), email.subject());
                    assert_eq!(previous.to(), email.to());
                    return Ok(SentEmail {
                        message_id: previous.message_id().unwrap().to_owned(),
                    });
                }
                accepted.push(email);
                // Each new issuance reaches the recipient, but its first acknowledgement is lost.
                Err(EmailError::Unavailable)
            })
        }
    }
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let key = AssessmentLinkKey::parse(&"A".repeat(43)).unwrap();
    let replacement = AssessmentLinkKey::parse(&format!("{}A", "B".repeat(42))).unwrap();
    let sender = std::sync::Arc::new(Provider::default());
    let route = Route::for_test("test-account", "sender@example.test", sender.clone());
    let delivery = Delivery {
        pool: &fixture.pool,
        key: Some(&key),
        origin: "https://example.test",
        route: &route,
    };
    let job = ats_core::queue::AssessmentInvitation {
        organization_id: fixture.org.as_uuid(),
        submission_id: id.as_uuid(),
        signing_generation: 1,
        link_version: 1,
    };
    assert_eq!(delivery.deliver(job).await.unwrap(), Outcome::Retry);
    let changed = Delivery {
        key: Some(&replacement),
        ..delivery
    };
    assert_eq!(changed.deliver(job).await.unwrap(), Outcome::Failed);
    assert_eq!(sender.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(delivery.deliver(job).await.unwrap(), Outcome::Stale);
    let mut tx = fixture.transaction().await;
    fixture.staff().resend(&mut tx, id, None).await.unwrap();
    tx.commit().await.unwrap();
    let fresh = ats_core::queue::AssessmentInvitation {
        link_version: 2,
        ..job
    };
    assert_eq!(changed.deliver(fresh).await.unwrap(), Outcome::Retry);
    assert_eq!(changed.deliver(fresh).await.unwrap(), Outcome::Sent);
    assert_eq!(sender.attempts.load(Ordering::SeqCst), 3);
    let old = key.issue(id.as_uuid(), 1);
    for current_key in [&key, &replacement] {
        assert!(
            ats_core::assessments::runner::current(
                &fixture.pool,
                current_key,
                &old,
                "127.0.0.1".parse().unwrap(),
                Duration::from_secs(10),
                "https://example.test"
            )
            .await
            .is_err()
        );
    }
    let calls = sender.accepted.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0].message_id(), calls[1].message_id());
    assert_ne!(
        calls[0].idempotency_key().as_str(),
        calls[1].idempotency_key().as_str()
    );
}

#[tokio::test]
async fn invitation_retry_freezes_the_request_and_resend_fences_the_old_version() {
    use ats_core::assessments::delivery::{Delivery, Outcome, Route};
    use ats_core::email::{EmailError, RecordingEmailSender};
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let key = ats_core::assessments::credential::AssessmentLinkKey::parse(&"A".repeat(43)).unwrap();
    let sender = std::sync::Arc::new(RecordingEmailSender::new());
    let route = Route::for_test("test-account", "sender@example.test", sender.clone());
    let delivery = Delivery {
        pool: &fixture.pool,
        key: Some(&key),
        origin: "https://example.test",
        route: &route,
    };
    let job = ats_core::queue::AssessmentInvitation {
        organization_id: fixture.org.as_uuid(),
        submission_id: id.as_uuid(),
        signing_generation: 1,
        link_version: 1,
    };
    let disabled = Delivery {
        key: None,
        ..delivery
    };
    assert_eq!(disabled.deliver(job).await.unwrap(), Outcome::Parked);
    sender.fail_next(EmailError::Unavailable);
    assert_eq!(delivery.deliver(job).await.unwrap(), Outcome::Retry);
    let rows = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    let row: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(row["attempts"], 1);
    let message = row["frozen_delivery"]["message_id"].as_str().unwrap();
    let token = key.issue(id.as_uuid(), 1);
    assert!(!rows[0].contains(&token));
    let replacement = std::sync::Arc::new(RecordingEmailSender::new());
    let other = Route::for_test(
        "different-account",
        "sender@example.test",
        replacement.clone(),
    );
    let changed = Delivery {
        route: &other,
        ..delivery
    };
    assert_eq!(changed.deliver(job).await.unwrap(), Outcome::Retry);
    assert!(replacement.sent().is_empty());
    assert_eq!(delivery.deliver(job).await.unwrap(), Outcome::Sent);
    assert_eq!(delivery.deliver(job).await.unwrap(), Outcome::Stale);
    let messages = sender.sent();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].message_id, message);
    let mail = &messages[0].email;
    assert!(mail.text_body().contains(&token));
    assert!(!mail.text_body().contains("Example Candidate"));
    assert!(!mail.text_body().contains("Applicants 30"));
    let mut tx = fixture.transaction().await;
    fixture.staff().resend(&mut tx, id, None).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(delivery.deliver(job).await.unwrap(), Outcome::Stale);
    assert_eq!(
        delivery
            .deliver(ats_core::queue::AssessmentInvitation {
                link_version: 2,
                ..job
            })
            .await
            .unwrap(),
        Outcome::Sent
    );
    let messages = sender.sent();
    assert_ne!(messages[0].message_id, messages[1].message_id);
    assert_ne!(
        messages[0].email.idempotency_key().as_str(),
        messages[1].email.idempotency_key().as_str()
    );
    assert!(!messages[1].email.text_body().contains(&token));
    assert!(!testing::snapshot(&fixture.pool, "assessment_submissions").await[0].contains(&token));
}

#[tokio::test]
async fn invitation_delivers_a_localized_fragment_link_through_mailpit() {
    use ats_core::assessments::delivery::{Delivery, Outcome, Route};
    use ats_core::email::{EmailBackend, EmailSettings, Mailbox};
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE candidates SET locale = 'pt-BR' WHERE organization_id = '{}' AND id = '{}'",
            fixture.org, fixture.candidate
        ),
    )
    .await;
    let id = fixture.send(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let mailpit = testing::mailpit::Mailpit::from_env();
    let settings = EmailSettings {
        from: Mailbox::with_name("sender@example.test", "Private organization").unwrap(),
        backend: EmailBackend::Smtp(mailpit.smtp_settings()),
    };
    let route = Route::new("local-mailpit", &settings).unwrap();
    let key = ats_core::assessments::credential::AssessmentLinkKey::parse(&"A".repeat(43)).unwrap();
    let delivery = Delivery {
        pool: &fixture.pool,
        key: Some(&key),
        origin: "https://example.test",
        route: &route,
    };
    let job = ats_core::queue::AssessmentInvitation {
        organization_id: fixture.org.as_uuid(),
        submission_id: id.as_uuid(),
        signing_generation: 1,
        link_version: 1,
    };
    let claim = delivery.claim(job).await.unwrap().unwrap();
    let message_id = claim.message_id().to_owned();
    assert_eq!(delivery.deliver(job).await.unwrap(), Outcome::Stale);
    assert_eq!(delivery.handoff(claim).await.unwrap(), Outcome::Sent);
    let message = mailpit
        .find_by_message_id(&message_id, Duration::from_secs(10))
        .await;
    let template = include_str!("../src/country_packs/generic/assessments/invitation.pt-BR.txt");
    assert_eq!(message.subject, template.lines().next().unwrap());
    assert_ne!(message.subject, "Assessment invitation");
    assert_eq!(message.to[0].address, "first@example.test");
    assert_eq!(message.from.address, "sender@example.test");
    assert!(
        message
            .header("From")
            .iter()
            .all(|value| !value.contains("Private organization"))
    );
    let token = key.issue(id.as_uuid(), 1);
    assert!(message.text.contains(&format!(
        "https://example.test/assessments/open#token={token}"
    )));
    assert!(message.header("X-Veytor-Idempotency-Key").is_empty());
    assert!(message.header("X-Talvoro-Idempotency-Key").is_empty());
    assert!(message.header("Idempotency-Key").is_empty());
    let queued = testing::system_scalar(&fixture.pool, "SELECT input::text FROM underway.task")
        .await
        .unwrap();
    assert!(!queued.contains(&token) && !queued.contains("/assessments/open#token="));
    for table in ["assessment_submissions", "audit_logs"] {
        let entries = testing::snapshot(&fixture.pool, table).await;
        assert!(entries.iter().all(|entry| !entry.contains(&token) && !entry.contains("/assessments/open#token=")));
        if table == "audit_logs" {
            assert!(
                entries
                    .iter()
                    .any(|entry| entry.contains("assessment.invitation_email_sent"))
            );
            assert!(
                entries
                    .iter()
                    .all(|entry| !entry.contains("first@example.test")
                        && !entry.contains(&message_id))
            );
        }
    }
    ats_core::assessments::runner::current(
        &fixture.pool,
        &key,
        &token,
        "127.0.0.1".parse().unwrap(),
        Duration::from_secs(10),
        "https://example.test",
    )
    .await
    .unwrap();
}

use ats_core::email::{BoxFuture, EmailError, EmailSender, OutboundEmail, SentEmail};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Barrier;
struct BlockingProvider {
    accepted: Barrier,
    release: Barrier,
    calls: AtomicUsize,
}
impl EmailSender for BlockingProvider {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.accepted.wait().await;
            self.release.wait().await;
            Ok(SentEmail {
                message_id: email.message_id().unwrap().to_owned(),
            })
        })
    }
}
impl BlockingProvider {
    fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            calls: AtomicUsize::new(0),
            accepted: Barrier::new(2),
            release: Barrier::new(2),
        })
    }
}

#[tokio::test]
async fn invitation_completion_cannot_overwrite_a_correction_during_provider_io() {
    use ats_core::assessments::delivery::{Delivery, Outcome, Route};
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let sender = BlockingProvider::new();
    let key = ats_core::assessments::credential::AssessmentLinkKey::parse(&"A".repeat(43)).unwrap();
    let route = Route::for_test("test-account", "sender@example.test", sender.clone());
    let delivery = Delivery {
        pool: &fixture.pool,
        key: Some(&key),
        origin: "https://example.test",
        route: &route,
    };
    let job = ats_core::queue::AssessmentInvitation {
        organization_id: fixture.org.as_uuid(),
        submission_id: id.as_uuid(),
        signing_generation: 1,
        link_version: 1,
    };
    let (result, ()) = tokio::join!(delivery.deliver(job), async {
        sender.accepted.wait().await;
        let mut tx = fixture.transaction().await;
        fixture.correct(&mut tx, "new@example.test").await;
        tx.commit().await.unwrap();
        sender.release.wait().await;
    });
    assert_eq!(result.unwrap(), Outcome::Stale);
    let rows = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    let row: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(row["invitation_email"], "recipient_changed");
    assert!(row["frozen_delivery"].is_null());
    assert!(
        testing::snapshot(&fixture.pool, "audit_logs")
            .await
            .iter()
            .all(|row| !row.contains("assessment.invitation_email_sent"))
    );
}

#[tokio::test]
async fn invitation_guards_sample_expiry_after_a_lock_only_wait() {
    use ats_core::assessments::delivery::{Delivery, Outcome, Route};
    for completion in [false, true] {
        for column in ["claimed_until", "expires_at"] {
            let fixture = Fixture::new().await;
            let mut tx = fixture.transaction().await;
            let id = fixture.send(&mut tx).await.unwrap();
            tx.commit().await.unwrap();
            let sender = BlockingProvider::new();
            let key = ats_core::assessments::credential::AssessmentLinkKey::parse(&"A".repeat(43))
                .unwrap();
            let route = Route::for_test("test-account", "sender@example.test", sender.clone());
            let delivery = Delivery {
                pool: &fixture.pool,
                key: Some(&key),
                origin: "https://example.test",
                route: &route,
            };
            let job = ats_core::queue::AssessmentInvitation {
                organization_id: fixture.org.as_uuid(),
                submission_id: id.as_uuid(),
                signing_generation: 1,
                link_version: 1,
            };

            let claim = delivery.claim(job).await.unwrap().unwrap();
            let mut tx = fixture.transaction().await;
            let scope = format!("organization_id = '{}' AND id = '{id}'", fixture.org);
            testing::execute_plain(&mut tx, &format!("UPDATE assessment_submissions SET {column}=clock_timestamp()+interval '1 second' WHERE {scope}")).await;
            tx.commit().await.unwrap();
            let before = testing::snapshot(&fixture.pool, "assessment_submissions").await;
            let audit = testing::snapshot(&fixture.pool, "audit_logs").await;
            let handoff = delivery.handoff(claim);
            tokio::pin!(handoff);
            if completion {
                tokio::select! {
                    _ = sender.accepted.wait() => (),
                    _ = &mut handoff => panic!("provider never accepted the request"),
                }
            }
            let mut holder = fixture.transaction().await;
            testing::execute_plain(
                &mut holder,
                &format!("SELECT id FROM assessment_submissions WHERE {scope} FOR UPDATE"),
            )
            .await;
            let pid = testing::backend_pid(&mut holder).await;
            let wait = async {
                if completion {
                    sender.release.wait().await;
                }
                testing::until_someone_waits_on(&fixture.pool, pid).await;
            };
            tokio::select! {
                _ = wait => (),
                _ = &mut handoff => panic!("guard bypassed the submission lock"),
            }
            while testing::system_scalar(&fixture.pool, &format!("SELECT ({column} > clock_timestamp())::text FROM assessment_submissions WHERE {scope}")).await.unwrap() == "true" {
        tokio::task::yield_now().await;
    }
            holder.commit().await.unwrap();
            assert_eq!(handoff.await.unwrap(), Outcome::Stale);
            assert_eq!(sender.calls.load(Ordering::SeqCst), usize::from(completion));
            assert_eq!(testing::snapshot(&fixture.pool, "audit_logs").await, audit);
            let after = testing::snapshot(&fixture.pool, "assessment_submissions").await;
            if column == "claimed_until" {
                assert_eq!(after, before);
            } else {
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&after[0]).unwrap()["invitation_email"],
                    "failed"
                );
            }
        }
    }
}

#[tokio::test]
async fn invitation_recovery_preserves_the_frozen_request_and_stops_at_five_claims() {
    use ats_core::assessments::delivery::{Delivery, Outcome, Route};
    use ats_core::email::RecordingEmailSender;
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let sender = std::sync::Arc::new(RecordingEmailSender::new());
    let key = ats_core::assessments::credential::AssessmentLinkKey::parse(&"A".repeat(43)).unwrap();
    let route = Route::for_test("test-account", "sender@example.test", sender.clone());
    let delivery = Delivery {
        pool: &fixture.pool,
        key: Some(&key),
        origin: "https://example.test",
        route: &route,
    };
    let job = ats_core::queue::AssessmentInvitation {
        organization_id: fixture.org.as_uuid(),
        submission_id: id.as_uuid(),
        signing_generation: 1,
        link_version: 1,
    };

    let mut frozen = serde_json::Value::Null;
    for count in 1..=5 {
        let claim = delivery.claim(job).await.unwrap().unwrap();
        let mut tx = fixture.transaction().await;
        testing::execute_plain(&mut tx, &format!("UPDATE assessment_submissions SET claimed_until=clock_timestamp(),updated_at=clock_timestamp()-interval '20 minutes' WHERE organization_id='{}' AND id='{id}'",fixture.org)).await;
        tx.commit().await.unwrap();
        testing::system_execute(
            &fixture.pool,
            "DELETE FROM underway.task WHERE task_queue_name='assessments.invitation_email'",
        )
        .await;
        assert_eq!(
            delivery.recover(fixture.org, &fixture.queue).await.unwrap(),
            usize::from(count < 5)
        );
        let row: serde_json::Value = serde_json::from_str(
            &testing::snapshot(&fixture.pool, "assessment_submissions").await[0],
        )
        .unwrap();
        assert_eq!(row["attempts"], count);
        if count == 1 {
            frozen = row["frozen_delivery"].clone();
        }
        assert_eq!(claim.message_id(), frozen["message_id"]);
        if count < 5 {
            assert_eq!(row["frozen_delivery"], frozen);
        } else {
            assert_eq!(row["invitation_email"], "failed");
            assert!(row["frozen_delivery"].is_null());
            assert!(row["claim_token"].is_null());
        }
        assert_eq!(delivery.handoff(claim).await.unwrap(), Outcome::Stale);
    }
    assert_eq!(delivery.deliver(job).await.unwrap(), Outcome::Stale);
    assert!(sender.sent().is_empty());
    let mut tx = fixture.transaction().await;
    fixture.staff().resend(&mut tx, id, None).await.unwrap();
    tx.commit().await.unwrap();
    let row: serde_json::Value =
        serde_json::from_str(&testing::snapshot(&fixture.pool, "assessment_submissions").await[0])
            .unwrap();
    assert_eq!(row["attempts"], 0);
    assert_eq!(row["link_version"], 2);
    assert_eq!(
        delivery
            .deliver(ats_core::queue::AssessmentInvitation {
                link_version: 2,
                ..job
            })
            .await
            .unwrap(),
        Outcome::Sent
    );
    assert_eq!(sender.sent().len(), 1);
}

#[tokio::test]
async fn expired_claim_and_correction_cannot_send_or_complete_a_replacement() {
    use ats_core::assessments::delivery::{Delivery, Outcome, Route};
    use ats_core::email::RecordingEmailSender;
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let key = ats_core::assessments::credential::AssessmentLinkKey::parse(&"A".repeat(43)).unwrap();
    let sender = std::sync::Arc::new(RecordingEmailSender::new());
    let route = Route::for_test("test-account", "sender@example.test", sender.clone());
    let delivery = Delivery {
        pool: &fixture.pool,
        key: Some(&key),
        origin: "https://example.test",
        route: &route,
    };
    let job = ats_core::queue::AssessmentInvitation {
        organization_id: fixture.org.as_uuid(),
        submission_id: id.as_uuid(),
        signing_generation: 1,
        link_version: 1,
    };
    let old = delivery.claim(job).await.unwrap().unwrap();
    let mut tx = fixture.transaction().await;
    testing::execute_plain(&mut tx, &format!(
        "UPDATE assessment_submissions SET claimed_until = clock_timestamp() WHERE organization_id='{}' AND id='{id}'",
        fixture.org
    )).await;
    tx.commit().await.unwrap();
    let next = delivery.claim(job).await.unwrap().unwrap();
    assert_eq!(old.message_id(), next.message_id());
    assert_eq!(delivery.handoff(old).await.unwrap(), Outcome::Stale);
    let mut tx = fixture.transaction().await;
    fixture.correct(&mut tx, "next@example.test").await;
    tx.commit().await.unwrap();
    assert_eq!(delivery.handoff(next).await.unwrap(), Outcome::Stale);
    assert!(sender.sent().is_empty());
    let rows = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    let row: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(row["invitation_email"], "recipient_changed");
    assert_eq!(row["attempts"], 2);
    for key in ["frozen_delivery", "claim_token", "claimed_until"] {
        assert!(row[key].is_null());
    }
}

#[tokio::test]
async fn portal_export_checks_the_absolute_cutoff_independently() {
    // The production check enforces idle <= absolute. Isolate the two
    // predicates in this disposable database with a deliberately inverted pair.
    let fixture = Fixture::new().await;
    let portal = fixture.portal().await;
    let now = jiff::Timestamp::from_microsecond(jiff::Timestamp::now().as_microsecond()).unwrap();
    let clock = ats_core::ai::ManualClock::new(now);
    let mut tx = fixture.transaction().await;
    let constraint=testing::system_scalar(&fixture.pool,"SELECT conname::text FROM pg_constraint WHERE conrelid='portal_sessions'::regclass AND pg_get_constraintdef(oid) LIKE '%idle_expires_at <= absolute_expires_at%'").await.unwrap();
    testing::execute_plain(
        &mut tx,
        &format!("ALTER TABLE portal_sessions DROP CONSTRAINT {constraint}"),
    )
    .await;
    testing::execute_plain(&mut tx,&format!("UPDATE portal_sessions SET absolute_expires_at='{now}', idle_expires_at='{now}'::timestamptz+interval '1 hour' WHERE organization_id='{}' AND candidate_id='{}'",fixture.org,fixture.candidate)).await;
    assert!(matches!(
        fixture
            .export_in(&mut tx, &portal, fixture.candidate, &clock)
            .await,
        Err(export::ExportError::SessionEnded)
    ));
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn export_and_correction_serialize_in_both_orders() {
    for export_first in [false, true] {
        let fixture = Fixture::new().await;
        let portal = fixture.portal().await;
        let staff = fixture.staff_audience().await;
        let mut tx = fixture.transaction().await;
        let id = fixture.send(&mut tx).await.unwrap();
        tx.commit().await.unwrap();
        let mut holder = fixture.transaction().await;
        let pid = testing::backend_pid(&mut holder).await;
        if export_first {
            let entries = fixture
                .export_in(
                    &mut holder,
                    &portal,
                    fixture.candidate,
                    &ats_core::ai::SystemClock,
                )
                .await
                .unwrap();
            assert_eq!(entries[0]["id"], id.to_string());
            let mut writer = fixture.transaction().await;
            let owner = &fixture;
            let correction = async move {
                owner.correct(&mut writer, "corrected@example.test").await;
                writer.commit().await.unwrap();
            };
            tokio::pin!(correction);
            tokio::select! {
                _=testing::until_someone_waits_on(&fixture.pool,pid)=>(),
                _=&mut correction=>panic!("correction bypassed export"),
            }
            holder.commit().await.unwrap();
            correction.await;
        } else {
            fixture.correct(&mut holder, "corrected@example.test").await;
            let export = fixture.export(&portal);
            tokio::pin!(export);
            tokio::select! {
                _=testing::until_someone_waits_on(&fixture.pool,pid)=>(),
                _=&mut export=>panic!("export bypassed correction"),
            }
            holder.commit().await.unwrap();
            assert!(matches!(
                export.await,
                Err(export::ExportError::SessionEnded)
            ));
        }
        assert!(matches!(
            fixture.export(&portal).await,
            Err(export::ExportError::SessionEnded)
        ));
        assert_eq!(fixture.export(&staff).await.unwrap(), serde_json::json!([]));
    }
}

#[tokio::test]
async fn portal_export_rechecks_both_expiries_after_the_candidate_lock() {
    for column in ["idle_expires_at", "absolute_expires_at"] {
        let fixture = Fixture::new().await;
        let portal = fixture.portal().await;
        let mut tx = fixture.transaction().await;
        fixture.send(&mut tx).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = fixture.transaction().await;
        ats_core::repo::candidates::get_for_update(&mut tx, fixture.unit, fixture.candidate)
            .await
            .unwrap()
            .unwrap();
        let pid = testing::backend_pid(&mut tx).await;
        let before = testing::snapshot(&fixture.pool, "privacy_requests").await;
        let audit = testing::snapshot(&fixture.pool, "audit_logs").await;
        let export = fixture.export(&portal);
        tokio::pin!(export);
        tokio::select! {
            _ = testing::until_someone_waits_on(&fixture.pool, pid) => (),
            _ = &mut export => panic!("export bypassed the candidate lock"),
        }
        let expiry = if column == "absolute_expires_at" {
            "idle_expires_at = clock_timestamp(), absolute_expires_at = clock_timestamp()"
        } else {
            "idle_expires_at = clock_timestamp()"
        };
        testing::execute_plain(&mut tx,&format!("UPDATE portal_sessions SET {expiry} WHERE organization_id='{}' AND candidate_id='{}'",fixture.org,fixture.candidate)).await;
        tx.commit().await.unwrap();
        assert!(matches!(
            export.await,
            Err(export::ExportError::SessionEnded)
        ));
        assert_eq!(
            testing::snapshot(&fixture.pool, "privacy_requests").await,
            before
        );
        assert_eq!(testing::snapshot(&fixture.pool, "audit_logs").await, audit);
    }
}

#[tokio::test]
async fn corrected_started_attempt_loses_answers_while_final_result_survives_without_a_live_link() {
    for final_result in [false, true] {
        let fixture = Fixture::new().await;
        let mut tx = fixture.transaction().await;
        let id = fixture.send(&mut tx).await.unwrap();
        let status = if final_result { "submitted" } else { "started" };
        let finalized = if final_result { "now()" } else { "NULL" };
        testing::execute_plain(&mut tx, &format!(
            "UPDATE assessment_submissions SET status='{status}', started_at=now(), deadline_at=expires_at,
             answers='{{\"block\":{{\"revision\":1,\"most\":\"a\",\"least\":\"b\"}}}}',
             answers_saved_at=now(), finalized_at={finalized}, notice_version=1, notice_sha256=repeat('a',64),
             invitation_email='sent' WHERE organization_id='{}' AND id='{id}'", fixture.org
        )).await;
        fixture.correct(&mut tx, "second@example.test").await;
        fixture.correct(&mut tx, "first@example.test").await;
        tx.commit().await.unwrap();
        let rows = testing::snapshot(&fixture.pool, "assessment_submissions").await;
        let row: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
        if final_result {
            assert_eq!(row["status"], "submitted");
            assert_eq!(row["link_version"], 3);
            assert!(!row["answers_saved_at"].is_null());
            assert_eq!(row["answers"]["block"]["revision"], 1);
        } else {
            assert_eq!(row["status"], "cancelled");
            assert_eq!(row["cancel_reason"], "recipient_changed");
            assert_eq!(row["link_version"], 2);
            assert_eq!(row["answers"], serde_json::json!({}));
            assert!(row["answers_saved_at"].is_null());
        }
    }
}

#[tokio::test]
async fn correction_back_never_restores_an_emailed_link_or_cancels_a_shared_one() {
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    let initial = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    let candidate = ats_core::ids::CandidateId::from_uuid(initial.candidate_id);
    let mut fields = ats_core::repo::candidates::get_for_update(&mut tx, fixture.unit, candidate)
        .await
        .unwrap()
        .unwrap()
        .fields()
        .unwrap();
    for (email, version) in [("second@example.test", 2), ("first@example.test", 3)] {
        fields.email = Some(email.into());
        ats_core::repo::candidates::update_dated(
            &mut tx,
            &testing::digest_keys(),
            fixture.unit,
            candidate,
            &fields,
            None,
            "2026-01-01T00:00:00Z".parse().unwrap(),
        )
        .await
        .unwrap();
        let changed = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
            .await
            .unwrap();
        assert_eq!(changed.link_version, version);
        assert_eq!(changed.invitation_email, "recipient_changed");
        assert_eq!(changed.status, "invited");
    }
    assert_eq!(fixture.staff().share(&mut tx, id).await.unwrap(), 4);
    fields.email = Some("third@example.test".into());
    ats_core::repo::candidates::update_dated(
        &mut tx,
        &testing::digest_keys(),
        fixture.unit,
        candidate,
        &fields,
        None,
        "2026-01-01T00:00:00Z".parse().unwrap(),
    )
    .await
    .unwrap();
    let shared = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert_eq!(shared.link_version, 4);
    assert_eq!(shared.invitation_email, "shared");
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn void_hides_results_preserves_the_record_and_releases_the_template() {
    let fixture = Fixture::new().await;
    let portal = fixture.portal().await;
    let staff = fixture.staff_audience().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    assert!(matches!(
        fixture
            .staff()
            .void(&mut tx, id, VoidReason::WrongRecipient)
            .await,
        Err(StaffError::NotFinal)
    ));
    let answers = ats_core::assessments::disc::INSTRUMENT_V1.blocks.iter().map(|block| {
        (block.id.to_owned(), serde_json::json!({"revision":1,"most":block.statement_ids[0],"least":block.statement_ids[1]}))
    }).collect::<serde_json::Map<_,_>>();
    let vector = serde_json::from_value::<ats_core::assessments::scoring::Answers>(
        serde_json::Value::Object(answers.clone()),
    )
    .unwrap()
    .disc_vector()
    .unwrap();
    testing::execute_plain(&mut tx, &format!(
        "UPDATE assessment_submissions SET status='submitted', started_at=now(), deadline_at=expires_at,
            answers='{}', disc_d={}, disc_i={}, disc_s={}, disc_c={},
            finalized_at=now(), notice_version=1, notice_sha256=repeat('a',64),
            invitation_email='sent' WHERE organization_id='{}' AND id='{}'",
        serde_json::Value::Object(answers), vector.d, vector.i, vector.s, vector.c, fixture.org, id
    )).await;
    let before = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert_eq!(before.disc.unwrap().0, vector);
    assert!(before.answers.0.get("b01").is_some());
    fixture
        .staff()
        .void(&mut tx, id, VoidReason::WrongRecipient)
        .await
        .unwrap();
    let detail = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert!(detail.results_voided);
    assert_eq!(detail.cancel_reason.as_deref(), Some("staff_voided"));
    assert_eq!(detail.finalized_at, before.finalized_at);
    assert_eq!(detail.started_at, before.started_at);
    assert_eq!(detail.progression.as_deref(), Some("voided"));
    assert!(detail.disc.is_none());
    assert!(detail.answers.0.get("b01").is_none());
    assert!(detail.earned_points.is_none());
    assert!(matches!(
        fixture.staff().void(&mut tx, id, VoidReason::Other).await,
        Err(StaffError::Finalized)
    ));
    let replacement = fixture.send(&mut tx).await.unwrap();
    assert_ne!(replacement, id);
    tx.commit().await.unwrap();
    let rows = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    let stored = rows
        .iter()
        .map(|row| serde_json::from_str::<serde_json::Value>(row).unwrap())
        .find(|row| row["id"] == id.to_string())
        .unwrap();
    assert_eq!(stored["disc_d"], vector.d);
    assert_eq!(stored["answers"]["b01"]["most"], "b01s1");
    let audit = testing::snapshot(&fixture.pool, "audit_logs").await;
    let event = audit
        .iter()
        .find(|entry| entry.contains("assessment.voided"))
        .unwrap();
    assert!(!event.contains("wrong_recipient"));
    assert!(!event.contains("first@example.test"));
    assert!(!event.contains("Applicants 30 or younger"));
    use ats_core::privacy::erasure::{Erasure, ErasureStatus, Requester};
    let erasure =
        Erasure::new(fixture.pool.clone(), testing::digest_keys()).with_test_profiles(|country| {
            let mut profile =
                ats_core::country_packs::CountryPackRegistry::privacy_profile(country);
            profile.legal_hold_days = 365;
            profile
        });
    erasure.prepare().await.unwrap();
    // Exercise the last day of the hold and its exact release using the candidate's activity date.
    let activity = FIXTURE_ACTIVITY.parse().unwrap();
    let release = ats_core::candidates::retention_until(activity, 365);
    let mut reference = CandidateRef {
        business_unit_id: fixture.unit,
        candidate_id: fixture.candidate,
        at: ats_core::candidates::retention_until(activity, 364),
    };
    let mut tx = fixture.transaction().await;
    let receipt = erasure
        .erase(&mut tx, &reference, Requester::Staff(fixture.actor), None)
        .await
        .unwrap();
    assert_eq!(receipt.status, ErasureStatus::Scheduled);
    assert_eq!(receipt.execute_after, Some(release));
    tx.commit().await.unwrap();
    for audience in [&portal, &staff] {
        let data = fixture.export(audience).await.unwrap();
        assert_eq!(data[0]["id"], replacement.to_string());
        assert!(!data.to_string().contains("b01s1"));
    }
    assert_eq!(
        testing::snapshot(&fixture.pool, "assessment_submissions").await,
        rows
    );
    reference.at = receipt.execute_after.unwrap();
    let mut tx = fixture.transaction().await;
    let receipt = erasure
        .erase(&mut tx, &reference, Requester::Staff(fixture.actor), None)
        .await
        .unwrap();
    assert_eq!(receipt.status, ErasureStatus::Completed);
    tx.commit().await.unwrap();
    let mut tx = fixture.transaction().await;
    let erased = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert!(erased.results_erased && erased.results_voided);
    assert!(erased.disc.is_none() && erased.answers.0.get("b01").is_none());
    assert_eq!(erased.finalized_at, before.finalized_at);
    tx.commit().await.unwrap();
    let rows = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    assert!(rows.iter().all(|row| !row.contains("b01s1")));
}

#[tokio::test]
async fn no_email_resend_queues_only_after_a_recipient_is_added() {
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    testing::execute_plain(&mut tx, &format!(
        "UPDATE candidates SET email=NULL, linkedin_url='https://www.linkedin.com/in/example' WHERE organization_id='{}' AND business_unit_id='{}'",
        fixture.org, fixture.unit
    )).await;
    let id = fixture.send(&mut tx).await.unwrap();
    assert_eq!(fixture.staff().resend(&mut tx, id, None).await.unwrap(), 2);
    let initial = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert_eq!(initial.invitation_email, "no_email");
    tx.commit().await.unwrap();
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(queued, 0);
    let mut tx = fixture.transaction().await;
    testing::execute_plain(&mut tx, &format!(
        "UPDATE candidates SET email='second@example.test' WHERE organization_id='{}' AND business_unit_id='{}'",
        fixture.org, fixture.unit
    )).await;
    assert_eq!(fixture.staff().resend(&mut tx, id, None).await.unwrap(), 3);
    let updated = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert_eq!(updated.invitation_email, "pending");
    assert_eq!(updated.expires_at, initial.expires_at);
    tx.commit().await.unwrap();
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(queued, 1);
}

#[tokio::test]
async fn share_and_cancel_fence_an_outstanding_delivery_without_renewing_expiry() {
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    let original = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert_eq!(fixture.staff().share(&mut tx, id).await.unwrap(), 2);
    let shared = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert_eq!(shared.invitation_email, "shared");
    assert_eq!(shared.expires_at, original.expires_at);
    fixture.staff().cancel(&mut tx, id).await.unwrap();
    let cancelled = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert_eq!(cancelled.status, "cancelled");
    assert_eq!(cancelled.cancel_reason.as_deref(), Some("staff"));
    assert!(matches!(
        fixture.staff().resend(&mut tx, id, None).await,
        Err(StaffError::Finalized)
    ));
    assert!(matches!(
        fixture.staff().share(&mut tx, id).await,
        Err(StaffError::Finalized)
    ));
    let replacement = fixture.send(&mut tx).await.unwrap();
    assert_ne!(id, replacement);
    tx.commit().await.unwrap();
    let tasks: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(tasks, 2);
}

#[tokio::test]
async fn country_change_blocks_resend_of_the_original_snapshot_without_writing() {
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    // The edited library template is safe, but the issued snapshot still has the age phrase.
    testing::execute_plain(&mut tx, &format!(
        "UPDATE assessment_templates SET title = 'Revised title' WHERE organization_id = '{}' AND id = '{}'",
        fixture.org, fixture.template
    )).await;
    fixture.change_country(&mut tx).await;
    tx.commit().await.unwrap();
    let before = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    let audit = testing::snapshot(&fixture.pool, "audit_logs").await;
    let tasks: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    let mut tx = fixture.transaction().await;
    let result = fixture.staff().resend(&mut tx, id, Some(14)).await;
    assert!(matches!(
        result,
        Err(StaffError::Template(TemplateError::Blocked(_)))
    ));
    tx.commit().await.unwrap();
    assert_eq!(
        testing::snapshot(&fixture.pool, "assessment_submissions").await,
        before
    );
    assert_eq!(testing::snapshot(&fixture.pool, "audit_logs").await, audit);
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(queued, tasks);
}

#[tokio::test]
async fn resend_rotates_the_link_and_resets_the_delivery_claim() {
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    let original = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    testing::execute_plain(&mut tx, &format!(
        "UPDATE assessment_submissions SET invitation_email='sending', attempts=2,
         claimed_until=now()+interval '1 minute', claim_token=gen_random_uuid(), frozen_delivery='{{}}'
         WHERE organization_id = '{}' AND id = '{}'", fixture.org, id
    )).await;
    let version = fixture.staff().resend(&mut tx, id, Some(14)).await.unwrap();
    assert_eq!(version, 2);
    let updated = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert_eq!(updated.link_version, 2);
    assert_eq!(updated.invitation_email, "pending");
    assert!(updated.expires_at > original.expires_at);
    tx.commit().await.unwrap();
    let rows = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    let row: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(row["attempts"], 0);
    for key in [
        "claim_token",
        "claimed_until",
        "frozen_delivery",
        "shared_at",
    ] {
        assert!(row[key].is_null());
    }
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(queued, 2);
}

#[tokio::test]
async fn held_and_archived_sends_leave_no_issuance_or_audit() {
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    for held in [true, false] {
        testing::execute_plain(&mut tx, &format!(
            "UPDATE applications SET automations_held = {held} WHERE organization_id = '{}' AND id = '{}'",
            fixture.org, fixture.application
        )).await;
        if held {
            assert!(matches!(fixture.send(&mut tx).await, Err(StaffError::Held)));
        } else {
            templates::archive(
                &mut tx,
                fixture.unit,
                fixture.template,
                jiff::Timestamp::now(),
            )
            .await
            .unwrap();
            assert!(matches!(
                fixture.send(&mut tx).await,
                Err(StaffError::Template(TemplateError::Archived))
            ));
        }
    }
    tx.commit().await.unwrap();
    assert!(
        testing::snapshot(&fixture.pool, "assessment_submissions")
            .await
            .is_empty()
    );
    assert!(
        testing::snapshot(&fixture.pool, "audit_logs")
            .await
            .is_empty()
    );
    assert_eq!(
        testing::system_scalar(&fixture.pool, "SELECT count(*)::text FROM underway.task")
            .await
            .unwrap(),
        "0"
    );
}

#[tokio::test]
async fn resend_and_country_changes_serialize_in_both_orders_for_both_packs() {
    for unit in [true, false] {
        for change_first in [true, false] {
            let fixture = std::sync::Arc::new(Fixture::new().await);
            let mut tx = fixture.transaction().await;
            let id = fixture.send(&mut tx).await.unwrap();
            tx.commit().await.unwrap();
            let before = testing::snapshot(&fixture.pool, "assessment_submissions").await;
            let audit = testing::snapshot(&fixture.pool, "audit_logs").await;
            let change = if unit {
                format!(
                    "UPDATE business_units SET country_code = 'US' WHERE organization_id = '{}' AND id = '{}'",
                    fixture.org, fixture.unit
                )
            } else {
                format!(
                    "UPDATE jobs SET location_country_code = 'US' WHERE organization_id = '{}' AND id = '{}'",
                    fixture.org, fixture.job
                )
            };
            let mut first = fixture.transaction().await;
            let pid = testing::backend_pid(&mut first).await;
            if change_first {
                testing::execute_plain(&mut first, &change).await;
            } else {
                assert_eq!(
                    fixture
                        .staff()
                        .resend(&mut first, id, Some(14))
                        .await
                        .unwrap(),
                    2
                );
            }
            let other = fixture.clone();
            let mut task = tokio::spawn(async move {
                let mut tx = other.transaction().await;
                let result = if change_first {
                    other.staff().resend(&mut tx, id, Some(14)).await
                } else {
                    testing::execute_plain(&mut tx, &change).await;
                    Ok(2)
                };
                tx.commit().await.unwrap();
                result
            });
            testing::until_waiters_on_or_done(&fixture.pool, pid, 1, &mut task).await;
            first.commit().await.unwrap();
            let result = task.await.unwrap();
            if change_first {
                assert!(matches!(
                    result,
                    Err(StaffError::Template(TemplateError::Blocked(_)))
                ));
                assert_eq!(
                    testing::snapshot(&fixture.pool, "assessment_submissions").await,
                    before
                );
                assert_eq!(testing::snapshot(&fixture.pool, "audit_logs").await, audit);
            } else {
                result.unwrap();
            }
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task")
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
            assert_eq!(count, if change_first { 1 } else { 2 });
        }
    }
}

#[tokio::test]
async fn country_change_first_blocks_send_without_issuance() {
    let fixture = std::sync::Arc::new(Fixture::new().await);
    let mut update = fixture.transaction().await;
    let pid = testing::backend_pid(&mut update).await;
    fixture.change_country(&mut update).await;
    let sender = fixture.clone();
    let mut task = tokio::spawn(async move {
        let mut tx = sender.transaction().await;
        let result = sender.send(&mut tx).await;
        tx.commit().await.unwrap();
        result
    });
    testing::until_waiters_on_or_done(&fixture.pool, pid, 1, &mut task).await;
    update.commit().await.unwrap();
    assert!(matches!(
        task.await.unwrap(),
        Err(StaffError::Template(TemplateError::Blocked(_)))
    ));
    let mut tx = fixture.transaction().await;
    assert_eq!(
        testing::count_rows(&mut tx, "assessment_submissions").await,
        0
    );
    assert_eq!(testing::count_rows(&mut tx, "audit_logs").await, 0);
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM underway.task")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(queued, 0);
}

#[tokio::test]
async fn send_first_holds_the_unit_country_until_commit() {
    let fixture = std::sync::Arc::new(Fixture::new().await);
    let mut send = fixture.transaction().await;
    let pid = testing::backend_pid(&mut send).await;
    fixture.send(&mut send).await.unwrap();
    let editor = fixture.clone();
    let mut task = tokio::spawn(async move {
        let mut tx = editor.transaction().await;
        editor.change_country(&mut tx).await;
        tx.commit().await.unwrap();
    });
    testing::until_waiters_on_or_done(&fixture.pool, pid, 1, &mut task).await;
    send.commit().await.unwrap();
    task.await.unwrap();
    let mut tx = fixture.transaction().await;
    assert_eq!(
        testing::count_rows(&mut tx, "assessment_submissions").await,
        1
    );
    assert_eq!(testing::count_rows(&mut tx, "audit_logs").await, 1);
}

struct RunnerLink {
    key: ats_core::assessments::credential::AssessmentLinkKey,
    token: String,
}

impl RunnerLink {
    fn new(id: AssessmentSubmissionId) -> Self {
        let key = ats_core::assessments::credential::AssessmentLinkKey::parse(
            testing::TEST_OFFER_LINK_KEY,
        )
        .unwrap();
        let token = key.issue(id.as_uuid(), 1);
        Self { key, token }
    }

    fn runner<'a>(&'a self, fixture: &'a Fixture) -> ats_core::assessments::runner::Runner<'a> {
        ats_core::assessments::runner::Runner {
            stage_entry: &fixture.stage_entry,
            pool: &fixture.pool,
            key: &self.key,
            token: &self.token,
            ip: "203.0.113.1".parse().unwrap(),
            lock_timeout: Duration::from_secs(10),
            origin: "https://example.test",
        }
    }

    async fn issue_questionnaire(
        fixture: &Fixture,
        passing: bool,
    ) -> (AssessmentSubmissionId, templates::Template) {
        let mut tx = fixture.transaction().await;
        let template = fixture
            .questionnaire(&mut tx, 1, 0, JobLanguage::EnUs)
            .await;
        let id = fixture
            .staff()
            .send(
                &mut tx,
                fixture.application,
                SendSettings {
                    template: template.id,
                    time_limit_minutes: Some(1),
                    passing_score: passing.then_some(80),
                    advance_to_stage_id: passing.then_some(fixture.target),
                    expires_in_days: None,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (id, template)
    }

    async fn start(&self, fixture: &Fixture) -> jiff::Timestamp {
        use ats_core::assessments::{deadline::Deadline, runner};
        let session = self.runner(fixture);
        let notice = runner::current(
            session.pool,
            session.key,
            session.token,
            session.ip,
            session.lock_timeout,
            session.origin,
        )
        .await
        .unwrap()
        .notice;
        let started = session
            .start(&fixture.queue, notice.version, &notice.sha256)
            .await
            .unwrap();
        Deadline::stored(started.deadline_at.unwrap().parse().unwrap()).cutoff()
    }
}

#[tokio::test]
async fn queued_job_writer_precedes_a_later_assessment_finalizer() {
    use ats_core::assessments::{
        runner::{self, Due},
        scoring::Answer,
    };
    use ats_core::queue::AssessmentFinalization;
    use jiff::SignedDuration;
    use sha2::{Digest, Sha256};

    let fixture = Fixture::new().await;
    let (id, template) = RunnerLink::issue_questionnaire(&fixture, true).await;
    let link = RunnerLink::new(id);
    let cutoff = link.start(&fixture).await;
    let question = &template.content.questions[0];
    link.runner(&fixture)
        .save(
            &question.id.to_string(),
            Answer::SingleChoice {
                revision: 1,
                option_id: question.options[0].id,
            },
        )
        .await
        .unwrap();

    let mut hash = Sha256::new();
    hash.update(b"veytor.job-gate.v1\0");
    hash.update(fixture.job.as_bytes());
    let gate = i64::from_be_bytes(hash.finalize()[..8].try_into().unwrap());
    let pool = &fixture.pool;
    let mut reader = fixture.transaction().await;
    let reader_pid = testing::backend_pid(&mut reader).await;
    testing::execute_plain(
        &mut reader,
        &format!("SELECT pg_advisory_xact_lock_shared({gate})"),
    )
    .await;
    let mut writer = fixture.transaction().await;
    let writer_pid = testing::backend_pid(&mut writer).await;
    let write = async {
        testing::execute_plain(
            &mut writer,
            &format!("SELECT pg_advisory_xact_lock({gate})"),
        )
        .await;
        testing::execute_plain(
            &mut writer,
            &format!(
                "SELECT id FROM jobs WHERE organization_id='{}' AND id='{}' FOR UPDATE",
                fixture.org, fixture.job
            ),
        )
        .await;
        writer.commit().await.unwrap();
    };
    let job = AssessmentFinalization {
        organization_id: fixture.org.as_uuid(),
        submission_id: id.as_uuid(),
    };
    let timeout = Duration::from_secs(10);
    let finalize = async {
        testing::until_someone_waits_on(pool, reader_pid).await;
        let late = cutoff + SignedDuration::from_micros(1);
        assert!(matches!(
            runner::at_test_time(
                late,
                runner::finalize_due(pool, job, timeout, Some(&fixture.stage_entry))
            )
            .await
            .unwrap(),
            Due::Done
        ));
    };
    let release = async {
        testing::until_someone_waits_on(pool, writer_pid).await;
        reader.commit().await.unwrap();
    };
    tokio::time::timeout(timeout, async { tokio::join!(write, finalize, release) })
        .await
        .unwrap();
    let mut tx = fixture.transaction().await;
    let result = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert_eq!(result.status, "timed_out");
    assert_eq!(result.passed, Some(true));
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn registered_writes_hold_admission_before_tenant_locks() {
    use ats_core::assessments::{
        jobs,
        runner::{self, Due, RunnerError},
        scoring::Answer,
    };
    use ats_core::queue::AssessmentFinalization;
    use jiff::SignedDuration;
    use serde_json::json;
    use tokio::sync::oneshot;

    let fixture = Fixture::new().await;
    let pool = &fixture.pool;
    let timeout = Duration::from_secs(10);
    enum Race {
        LateAfterSave,
        LateAfterSubmit,
        BodylessSubmit,
        Retry,
    }
    for race in [
        Race::LateAfterSave,
        Race::LateAfterSubmit,
        Race::BodylessSubmit,
        Race::Retry,
    ] {
        let submit = matches!(race, Race::LateAfterSubmit);
        let bodyless = matches!(race, Race::BodylessSubmit);
        let (id, template) = RunnerLink::issue_questionnaire(&fixture, false).await;
        let question = &template.content.questions[0];
        let item = question.id.to_string();
        let link = RunnerLink::new(id);
        let session = link.runner(&fixture);
        let start =
            jiff::Timestamp::from_second(jiff::Timestamp::now().as_second() - 20 * 60).unwrap();
        let cutoff = runner::at_test_time(start, link.start(&fixture)).await;
        let late = cutoff + SignedDuration::from_micros(1);
        let job = AssessmentFinalization {
            organization_id: fixture.org.as_uuid(),
            submission_id: id.as_uuid(),
        };
        let (notify, received) = oneshot::channel();
        let (resume, release) = oneshot::channel();
        let timely = runner::at_test_time(
            cutoff,
            runner::pause_after_receipt(notify, release, async {
                if submit {
                    let body = serde_json::from_value(
                        json!({(&item): {"revision":2,"option_id":question.options[0].id}}),
                    )
                    .unwrap();
                    session.submit(Some(body)).await.unwrap();
                } else {
                    session
                        .save(
                            &item,
                            Answer::SingleChoice {
                                revision: 2,
                                option_id: question.options[0].id,
                            },
                        )
                        .await
                        .unwrap();
                }
            }),
        );
        let compete = async {
            let pid = received.await.unwrap();
            let mut free = fixture.transaction().await;
            for (table, row) in [
                ("candidates", fixture.candidate.as_uuid()),
                ("applications", fixture.application),
                ("assessment_submissions", id.as_uuid()),
            ] {
                testing::execute_plain(&mut free, &format!(
                    "SELECT id FROM {table} WHERE organization_id='{}' AND id='{row}' FOR UPDATE NOWAIT", fixture.org
                )).await;
            }
            free.rollback().await.unwrap();
            assert!(
                matches!(runner::at_test_time(late, runner::finalize_due(pool, job, timeout, Some(&fixture.stage_entry))).await.unwrap(),
                Due::Defer { cutoff: original, .. } if original == cutoff)
            );
            if matches!(race, Race::Retry) {
                let tasks = async || {
                    sqlx::query_scalar::<_, i64>(
                        "SELECT (extract(epoch FROM created_at + delay)*1000000)::bigint
                        FROM underway.task WHERE task_queue_name='assessments.finalize'
                        AND input->'step_input' = $1::jsonb ORDER BY created_at + delay",
                    )
                    .bind(sqlx::types::Json(job))
                    .fetch_all(pool)
                    .await
                    .unwrap()
                };
                let at = jiff::Timestamp::from_microsecond(jiff::Timestamp::now().as_microsecond())
                    .unwrap();
                let due = at + SignedDuration::from_secs(1);
                let before = tasks().await;
                runner::at_test_time(
                    at,
                    fixture
                        .queue
                        .run_finalization(pool, job, timeout, Some(&fixture.stage_entry)),
                )
                .await
                .unwrap();
                let after = tasks().await;
                assert_eq!(after.len(), before.len() + 1);
                assert_eq!(after.last(), Some(&due.as_microsecond()));
                assert!(!before.contains(&due.as_microsecond()));
                resume.send(()).unwrap();
                return Some(due);
            }
            assert_eq!(jobs::overdue(pool).await.unwrap().1, 1);
            jobs::sweep(pool, fixture.org, timeout, Some(&fixture.stage_entry))
                .await
                .unwrap();
            let other = async {
                if bodyless {
                    runner::at_test_time(cutoff, session.submit(None))
                        .await
                        .unwrap();
                } else {
                    let answer = Answer::SingleChoice {
                        revision: 3,
                        option_id: question.options[1].id,
                    };
                    let result = runner::at_test_time(late, session.save(&item, answer)).await;
                    if submit {
                        assert!(matches!(result, Err(RunnerError::Finalized)));
                    } else {
                        assert!(matches!(result, Err(RunnerError::TimeOver)));
                    }
                }
            };
            let unblock = async {
                testing::until_someone_waits_on(pool, pid).await;
                let waiting: String = sqlx::query_scalar(
                    "SELECT query FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))",
                )
                .bind(pid)
                .fetch_one(pool)
                .await
                .unwrap();
                assert!(waiting.contains(if bodyless {
                    "assessments.order:"
                } else {
                    "assessments.cutoff:"
                }));
                let row: serde_json::Value = serde_json::from_str(
                    &testing::snapshot(pool, "assessment_submissions")
                        .await
                        .into_iter()
                        .find(|row| row.contains(&id.to_string()))
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(row["status"], "started");
                assert_eq!(row["answers"], json!({}));
                resume.send(()).unwrap();
            };
            tokio::join!(other, unblock);
            None
        };
        let ((), retry_at) = tokio::time::timeout(timeout, async { tokio::join!(timely, compete) })
            .await
            .unwrap();
        if let Some(at) = retry_at {
            runner::at_test_time(
                at,
                fixture
                    .queue
                    .run_finalization(pool, job, timeout, Some(&fixture.stage_entry)),
            )
            .await
            .unwrap();
        }
        let mut tx = fixture.transaction().await;
        let result = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
            .await
            .unwrap();
        assert_eq!(
            result.status,
            if submit || bodyless {
                "submitted"
            } else {
                "timed_out"
            }
        );
        assert_eq!(result.earned_points, Some(1));
        assert_eq!(result.answers.0.get(&item).unwrap().revision(), 2);
        tx.commit().await.unwrap();
        assert_eq!(
            testing::snapshot(pool, "audit_logs")
                .await
                .iter()
                .filter(|row| row.contains("assessment.finalized") && row.contains(&id.to_string()))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn runner_disc_results_match_the_instrument_and_partial_attempts_store_no_vector() {
    use ats_core::assessments::{
        disc::{self, INSTRUMENT_V1},
        runner::{self, RunnerError},
        scoring::Answer,
    };
    use jiff::SignedDuration;
    use serde_json::json;

    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let complete = fixture.send(&mut tx).await.unwrap();
    let another = templates::create(
        &mut tx,
        fixture.unit,
        CountryCode::parse("BR").unwrap(),
        TemplateKind::Disc,
        TemplateInput {
            title: "Second assessment".into(),
            language: JobLanguage::EnUs,
            instructions: "Choose one".into(),
            time_limit_minutes: None,
            questions: vec![],
        },
        CreatedBy::User(fixture.actor),
        jiff::Timestamp::now(),
    )
    .await
    .unwrap();
    let partial = fixture
        .staff()
        .send(
            &mut tx,
            fixture.application,
            SendSettings {
                template: another.id,
                time_limit_minutes: None,
                passing_score: None,
                advance_to_stage_id: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let picks = INSTRUMENT_V1.blocks.map(|block| {
        INSTRUMENT_V1
            .answer(block.id, block.statement_ids[0], block.statement_ids[1])
            .unwrap()
    });
    for (id, count) in [(complete, picks.len()), (partial, 1)] {
        let link = RunnerLink::new(id);
        let session = link.runner(&fixture);
        let cutoff = link.start(&fixture).await;
        let first = &INSTRUMENT_V1.blocks[0];
        let invalid = Answer::Disc {
            revision: 1,
            most: first.statement_ids[0].into(),
            least: first.statement_ids[0].into(),
        };
        assert!(matches!(
            runner::at_test_time(
                cutoff + SignedDuration::from_micros(1),
                session.save(first.id, invalid)
            )
            .await,
            Err(RunnerError::InvalidAnswer)
        ));
        let answers = INSTRUMENT_V1.blocks[..count].iter().map(|block| {
            (block.id.to_owned(), json!({"revision":1, "most":block.statement_ids[0], "least":block.statement_ids[1]}))
        }).collect::<serde_json::Map<_,_>>();
        session
            .submit(Some(serde_json::from_value(answers.into()).unwrap()))
            .await
            .unwrap();
        let row: serde_json::Value = serde_json::from_str(
            &testing::snapshot(&fixture.pool, "assessment_submissions")
                .await
                .into_iter()
                .find(|row| row.contains(&id.to_string()))
                .unwrap(),
        )
        .unwrap();
        let vector = disc::calculate(&picks);
        for (column, expected) in [
            ("disc_d", vector.d),
            ("disc_i", vector.i),
            ("disc_s", vector.s),
            ("disc_c", vector.c),
        ] {
            if id == complete {
                assert_eq!(row[column], expected);
            } else {
                assert!(row[column].is_null());
            }
        }
    }
}

#[tokio::test]
async fn sweep_expires_only_the_owning_tenants_lost_invitation_and_clears_its_claim() {
    use ats_core::assessments::{
        delivery::{Delivery, Outcome, Route},
        jobs,
    };
    use ats_core::email::RecordingEmailSender;

    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let link = RunnerLink::new(id);
    let sender = std::sync::Arc::new(RecordingEmailSender::new());
    let route = Route::for_test("test-account", "sender@example.test", sender.clone());
    let delivery = Delivery {
        pool: &fixture.pool,
        key: Some(&link.key),
        origin: "https://example.test",
        route: &route,
    };
    let job = ats_core::queue::AssessmentInvitation {
        organization_id: fixture.org.as_uuid(),
        submission_id: id.as_uuid(),
        signing_generation: 1,
        link_version: 1,
    };
    let claim = delivery.claim(job).await.unwrap().unwrap();
    let mut tx = fixture.transaction().await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE assessment_submissions SET expires_at=clock_timestamp()
        WHERE organization_id='{}' AND id='{id}'",
            fixture.org
        ),
    )
    .await;
    tx.commit().await.unwrap();
    testing::system_execute(
        &fixture.pool,
        "DELETE FROM underway.task WHERE task_queue_name='assessments.invitation_email'",
    )
    .await;
    let (foreign, _) = testing::create_organization(&fixture.pool, "other-sweep").await;
    let timeout = Duration::from_secs(5);
    let before = fixture.effects().await;
    let row: serde_json::Value = serde_json::from_str(&before.0[0]).unwrap();
    assert_eq!(row["invitation_email"], "sending");
    assert_eq!(row["frozen_delivery"]["message_id"], claim.message_id());
    jobs::sweep(&fixture.pool, foreign, timeout, Some(&fixture.stage_entry))
        .await
        .unwrap();
    assert_eq!(fixture.effects().await, before);
    jobs::sweep(
        &fixture.pool,
        fixture.org,
        timeout,
        Some(&fixture.stage_entry),
    )
    .await
    .unwrap();
    let row: serde_json::Value = serde_json::from_str(&fixture.effects().await.0[0]).unwrap();
    assert_eq!(row["status"], "expired");
    assert_eq!(row["invitation_email"], "failed");
    assert_eq!(row["attempts"], 1);
    assert!(!row["finalized_at"].is_null());
    for field in ["claim_token", "claimed_until", "frozen_delivery"] {
        assert!(row[field].is_null());
    }
    assert_eq!(delivery.handoff(claim).await.unwrap(), Outcome::Stale);
    assert!(sender.sent().is_empty());
}

#[tokio::test]
async fn runner_charges_state_errors_and_late_finalization_once() {
    use ats_core::assessments::runner::{self, RunnerError};
    use jiff::SignedDuration;

    let fixture = Fixture::new().await;
    let (id, _) = RunnerLink::issue_questionnaire(&fixture, false).await;
    let link = RunnerLink::new(id);
    let session = link.runner(&fixture);
    let start =
        jiff::Timestamp::from_second(jiff::Timestamp::now().as_second().div_euclid(3600) * 3600)
            .unwrap();
    let cutoff = runner::at_test_time(start, link.start(&fixture)).await;
    let late = cutoff + SignedDuration::from_micros(1);
    runner::at_test_time(late, async {
        assert!(matches!(
            session.submit(None).await,
            Err(RunnerError::TimeOver)
        ));
        for _ in 1..12 {
            assert!(matches!(
                session.submit(None).await,
                Err(RunnerError::Finalized)
            ));
        }
        assert!(matches!(
            session.submit(None).await,
            Err(RunnerError::Limited(_))
        ));
        let status = runner::submit_status(
            session.pool,
            session.key,
            session.token,
            session.ip,
            session.lock_timeout,
        )
        .await
        .unwrap();
        assert!(status.status == ats_core::assessments::deadline::Status::TimedOut);
    })
    .await;
}

#[tokio::test]
async fn rejected_runner_writes_consume_their_budget_without_finalizing() {
    use ats_core::assessments::{
        runner::{self, RunnerError},
        scoring::Answer,
    };
    use jiff::SignedDuration;
    use serde_json::json;

    let fixture = Fixture::new().await;
    let (id, template) = RunnerLink::issue_questionnaire(&fixture, false).await;
    let link = RunnerLink::new(id);
    let session = link.runner(&fixture);
    let start =
        jiff::Timestamp::from_second(jiff::Timestamp::now().as_second().div_euclid(3600) * 3600)
            .unwrap();
    let cutoff = runner::at_test_time(start, link.start(&fixture)).await;
    let late = cutoff + SignedDuration::from_micros(1);
    let question = &template.content.questions[0];
    let item = question.id.to_string();
    let valid = Answer::SingleChoice {
        revision: 1,
        option_id: question.options[0].id,
    };
    let before = fixture.effects().await;
    let rejected = async {
        for (id, answer) in [
            ("unknown", valid.clone()),
            (
                item.as_str(),
                Answer::SingleChoice {
                    revision: 0,
                    option_id: question.options[0].id,
                },
            ),
            (
                item.as_str(),
                Answer::SingleChoice {
                    revision: 1,
                    option_id: ats_core::ids::AssessmentOptionId::new(),
                },
            ),
        ] {
            assert!(matches!(
                session.save(id, answer).await,
                Err(RunnerError::InvalidAnswer)
            ));
        }
        for _ in 0..12 {
            let mixed = serde_json::from_value(json!({(&item): valid, "unknown": valid})).unwrap();
            assert!(matches!(
                session.submit(Some(mixed)).await,
                Err(RunnerError::InvalidAnswer)
            ));
        }
        assert!(matches!(
            session.submit(None).await,
            Err(RunnerError::Limited(_))
        ));
        let status = runner::submit_status(
            session.pool,
            session.key,
            session.token,
            session.ip,
            session.lock_timeout,
        )
        .await
        .unwrap();
        assert!(status.status == ats_core::assessments::deadline::Status::Started);
        for _ in 4..600 {
            assert!(matches!(
                session.save("unknown", valid.clone()).await,
                Err(RunnerError::InvalidAnswer)
            ));
        }
        assert!(matches!(
            session.save(&item, valid).await,
            Err(RunnerError::Limited(_))
        ));
        assert!(matches!(
            session.start(&fixture.queue, 1, "").await,
            Err(RunnerError::Limited(_))
        ));
    };
    runner::at_test_time(late, rejected).await;
    assert_eq!(fixture.effects().await, before);
}

#[tokio::test]
async fn cutoff_save_drains_before_submit_and_timeout_cannot_replace_the_score() {
    cutoff_race(CutoffRace::Submit).await;
}

#[tokio::test]
async fn cutoff_finalizer_wins_before_submit() {
    cutoff_race(CutoffRace::Finalizer).await;
}

#[tokio::test]
async fn cutoff_ordering_timeout_discards_the_submit_body() {
    cutoff_race(CutoffRace::OrderingTimeout).await;
}

#[tokio::test]
async fn cutoff_second_save_commits_before_timeout() {
    cutoff_race(CutoffRace::Save).await;
}

#[tokio::test]
async fn cutoff_late_save_waits_for_timely_submit() {
    cutoff_race(CutoffRace::LateSave).await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CutoffRace {
    LostJob,
    Submit,
    Finalizer,
    OrderingTimeout,
    Save,
    LateSave,
    LateFirst,
}

#[tokio::test]
async fn cutoff_late_save_wins_before_submit() {
    cutoff_race(CutoffRace::LateFirst).await;
}

#[tokio::test]
async fn cutoff_sweep_recovers_a_lost_job_and_clears_the_overdue_count() {
    cutoff_race(CutoffRace::LostJob).await;
}

async fn cutoff_race(scenario: CutoffRace) {
    use ats_core::assessments::{
        credential::AssessmentLinkKey,
        runner::{self, Due, RunnerError},
    };
    use ats_core::queue::AssessmentFinalization;
    use jiff::SignedDuration;
    use serde_json::json;

    let fixture = Fixture::new().await;
    progression::open_job(&fixture).await;
    progression::configure(
        &fixture,
        fixture.target,
        "Interview",
        vec![progression::email()],
    )
    .await;
    let mut tx = fixture.transaction().await;
    let template = fixture
        .questionnaire(&mut tx, 1, 0, JobLanguage::EnUs)
        .await;
    let question = &template.content.questions[0];
    let item = question.id.to_string();
    let answer = |revision, index: usize| {
        serde_json::from_value(json!({
            "revision": revision, "option_id": question.options[index].id
        }))
        .unwrap()
    };
    let id = fixture
        .staff()
        .send(
            &mut tx,
            fixture.application,
            SendSettings {
                template: template.id,
                time_limit_minutes: Some(1),
                passing_score: Some(80),
                advance_to_stage_id: Some(fixture.target),
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let key = AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap();
    let token = key.issue(id.as_uuid(), 1);
    let pool = &fixture.pool;
    let timeout = Duration::from_secs(10);
    let ip = "203.0.113.1".parse().unwrap();
    let origin = "https://example.test";
    let session = runner::Runner {
        stage_entry: &fixture.stage_entry,
        pool,
        key: &key,
        token: &token,
        ip,
        lock_timeout: timeout,
        origin,
    };
    let notice = runner::current(pool, &key, &token, ip, timeout, origin)
        .await
        .unwrap()
        .notice;
    let started = session
        .start(&fixture.queue, notice.version, &notice.sha256)
        .await
        .unwrap();
    let start: jiff::Timestamp = started.started_at.unwrap().parse().unwrap();
    let cutoff = start + SignedDuration::from_secs(90);
    assert_eq!(
        started
            .deadline_at
            .unwrap()
            .parse::<jiff::Timestamp>()
            .unwrap(),
        start + SignedDuration::from_secs(60)
    );
    let late = cutoff + SignedDuration::from_micros(1);
    let job = AssessmentFinalization {
        organization_id: fixture.org.as_uuid(),
        submission_id: id.as_uuid(),
    };
    let finalize = |at| {
        runner::at_test_time(
            at,
            runner::finalize_due(pool, job, timeout, Some(&fixture.stage_entry)),
        )
    };
    let backoff = SignedDuration::from_secs(1);
    assert!(matches!(
        finalize(cutoff).await.unwrap(),
        Due::Defer { cutoff: stored, retry_at } if stored == cutoff && retry_at == cutoff + backoff
    ));

    if matches!(
        scenario,
        CutoffRace::Submit | CutoffRace::Save | CutoffRace::LateSave
    ) {
        let mut held = fixture.transaction().await;
        testing::execute_plain(&mut held, &format!(
            "SELECT id FROM assessment_submissions WHERE organization_id='{}' AND id='{id}' FOR UPDATE",
            fixture.org
        )).await;
        let pid = testing::backend_pid(&mut held).await;
        let first = async {
            if scenario == CutoffRace::LateSave {
                let body = serde_json::from_value(
                    json!({(&item): {"revision": 2, "option_id": question.options[0].id}}),
                )
                .unwrap();
                let submitted = runner::at_test_time(cutoff, session.submit(Some(body)))
                    .await
                    .unwrap();
                assert!(submitted.status == ats_core::assessments::deadline::Status::Submitted);
            } else {
                let (revision, choice) = if scenario == CutoffRace::Save {
                    (1, 1)
                } else {
                    (2, 0)
                };
                runner::at_test_time(cutoff, session.save(&item, answer(revision, choice)))
                    .await
                    .unwrap();
            }
        };
        let second = async {
            testing::until_waiters_on(pool, pid, 1).await;
            match scenario {
                CutoffRace::Submit => {
                    let submitted = runner::at_test_time(cutoff, session.submit(None))
                        .await
                        .unwrap();
                    assert!(submitted.status == ats_core::assessments::deadline::Status::Submitted);
                }
                CutoffRace::Save => {
                    let saved = runner::at_test_time(cutoff, session.save(&item, answer(2, 0)))
                        .await
                        .unwrap();
                    assert_eq!(saved.revision, 2);
                }
                CutoffRace::LateSave => {
                    assert!(matches!(
                        runner::at_test_time(late, session.save(&item, answer(3, 1))).await,
                        Err(RunnerError::Finalized)
                    ));
                }
                _ => unreachable!(),
            }
        };
        let release = async {
            testing::until_waiters_on(pool, pid, 2).await;
            assert!(matches!(
                finalize(late).await.unwrap(),
                Due::Defer { cutoff: stored, retry_at } if stored == cutoff && retry_at == late + backoff
            ));
            held.commit().await.unwrap();
        };
        tokio::time::timeout(timeout, async { tokio::join!(first, second, release) })
            .await
            .unwrap();
    } else {
        runner::at_test_time(cutoff, session.save(&item, answer(2, 0)))
            .await
            .unwrap();
        let body = || {
            serde_json::from_value(
                json!({(&item): {"revision": 3, "option_id": question.options[1].id}}),
            )
            .unwrap()
        };
        if scenario == CutoffRace::LostJob {
            use ats_core::assessments::jobs;
            let mut tx = fixture.transaction().await;
            let lost = testing::try_execute(
                &mut tx,
                "DELETE FROM underway.task WHERE task_queue_name='assessments.finalize'
                 AND input #>> '{step_input,organization_id}' = $1::uuid::text
                 AND input #>> '{step_input,submission_id}' = $2::uuid::text",
                fixture.org.as_uuid(),
                id.as_uuid(),
            )
            .await
            .unwrap();
            assert_eq!(lost, 1);
            testing::execute_plain(&mut tx, &format!(
                "UPDATE assessment_submissions SET started_at=clock_timestamp()-interval '22 minutes',
                 deadline_at=clock_timestamp()-interval '21 minutes'
                 WHERE organization_id='{}' AND id='{id}'", fixture.org
            )).await;
            tx.commit().await.unwrap();
            let (_, count, age) = jobs::overdue(pool).await.unwrap();
            assert_eq!(count, 1);
            assert!(age >= 20 * 60);
            let mut held = fixture.transaction().await;
            testing::execute_plain(
                &mut held,
                &format!(
                    "SELECT id FROM candidates WHERE organization_id='{}' AND id='{}' FOR UPDATE",
                    fixture.org, fixture.candidate
                ),
            )
            .await;
            for _ in 0..3 {
                jobs::sweep(
                    pool,
                    fixture.org,
                    Duration::from_millis(50),
                    Some(&fixture.stage_entry),
                )
                .await
                .unwrap();
                assert_eq!(jobs::overdue(pool).await.unwrap().1, 1);
            }
            held.rollback().await.unwrap();
            jobs::sweep(pool, fixture.org, timeout, Some(&fixture.stage_entry))
                .await
                .unwrap();
            assert_eq!(jobs::overdue(pool).await.unwrap().1, 0);
        } else if scenario == CutoffRace::OrderingTimeout {
            let mut held = fixture.transaction().await;
            testing::execute_plain(&mut held, &format!(
                "SELECT pg_advisory_xact_lock_shared(hashtextextended('assessments.order:{id}', 0))"
            )).await;
            let short = runner::Runner {
                lock_timeout: Duration::from_millis(50),
                ..session
            };
            assert!(matches!(
                runner::at_test_time(cutoff, short.submit(Some(body()))).await,
                Err(RunnerError::Database(ats_core::db::DbError::LockTimeout))
            ));
            held.rollback().await.unwrap();
            assert!(matches!(
                runner::at_test_time(late, session.submit(Some(body()))).await,
                Err(RunnerError::TimeOver)
            ));
        } else if scenario == CutoffRace::LateFirst {
            let mut held = fixture.transaction().await;
            testing::execute_plain(&mut held, &format!(
                "SELECT pg_advisory_xact_lock_shared(hashtextextended('assessments.cutoff:{id}', 0))"
            )).await;
            let pid = testing::backend_pid(&mut held).await;
            let first = runner::at_test_time(late, session.save(&item, answer(3, 1)));
            let submit = async {
                testing::until_someone_waits_on(pool, pid).await;
                runner::at_test_time(cutoff, session.submit(Some(body()))).await
            };
            let release = async {
                testing::until_waiters_on(pool, pid, 2).await;
                held.commit().await.unwrap();
            };
            let (late_result, submit, ()) =
                tokio::time::timeout(timeout, async { tokio::join!(first, submit, release) })
                    .await
                    .unwrap();
            assert!(matches!(late_result, Err(RunnerError::TimeOver)));
            assert!(matches!(submit, Err(RunnerError::Finalized)));
        } else {
            let mut held = fixture.transaction().await;
            testing::execute_plain(
                &mut held,
                &format!(
                    "SELECT id FROM candidates WHERE organization_id='{}' AND id='{}' FOR UPDATE",
                    fixture.org, fixture.candidate
                ),
            )
            .await;
            let pid = testing::backend_pid(&mut held).await;
            let submit = async {
                testing::until_waiters_on(pool, pid, 1).await;
                runner::at_test_time(cutoff, session.submit(Some(body()))).await
            };
            let release = async {
                testing::until_waiters_on(pool, pid, 2).await;
                held.commit().await.unwrap();
            };
            let (job_result, submit, ()) = tokio::time::timeout(timeout, async {
                tokio::join!(finalize(late), submit, release)
            })
            .await
            .unwrap();
            assert!(matches!(job_result.unwrap(), Due::Done));
            assert!(matches!(submit, Err(RunnerError::Finalized)));
        }
    }
    assert!(matches!(finalize(late).await.unwrap(), Due::Done));
    assert!(matches!(
        runner::at_test_time(late, session.save(&item, answer(3, 1))).await,
        Err(RunnerError::Finalized)
    ));
    let mut tx = fixture.transaction().await;
    let result = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert_eq!(
        result.status,
        if matches!(scenario, CutoffRace::Submit | CutoffRace::LateSave) {
            "submitted"
        } else {
            "timed_out"
        }
    );
    assert_eq!(result.progression.as_deref(), Some("advanced"));
    let transition = result.progression_transition_id.unwrap();
    assert_eq!(testing::count_rows(&mut tx, "stage_transitions").await, 2);
    assert_eq!(
        testing::count_rows(&mut tx, "stage_automation_runs").await,
        1
    );
    assert_eq!(
        testing::pipeline::queued_stage_entry_jobs(pool).await,
        vec![transition]
    );
    assert_eq!(result.earned_points, Some(1));
    assert_eq!(result.answers.0.get(&item).unwrap().revision(), 2);
    tx.commit().await.unwrap();
    let audit = testing::snapshot(pool, "audit_logs").await;
    let moves: Vec<serde_json::Value> = audit
        .iter()
        .filter(|row| row.contains("application.stage_moved"))
        .map(|row| serde_json::from_str(row).unwrap())
        .collect();
    assert_eq!(moves.len(), 1);
    assert_eq!(moves[0]["actor"], Actor::System.to_json());
    assert_eq!(
        audit
            .iter()
            .filter(|row| row.contains("assessment.finalized"))
            .count(),
        1
    );
}

#[tokio::test]
async fn finalization_checks_the_invited_transition_after_return_to_the_same_stage() {
    ordered_progression(true, false, false).await;
}

#[tokio::test]
async fn combined_stage_left_precedes_archived_target_and_hold() {
    ordered_progression(true, true, true).await;
    ordered_progression(false, true, true).await;
    ordered_progression(false, false, true).await;
}

async fn ordered_progression(returned: bool, archived: bool, held: bool) {
    use ats_core::assessments::{credential::AssessmentLinkKey, runner};
    use serde_json::json;

    let fixture = Fixture::new().await;
    progression::open_job(&fixture).await;
    progression::configure(
        &fixture,
        fixture.target,
        "Interview",
        vec![progression::email()],
    )
    .await;
    let mut tx = fixture.transaction().await;
    let template = fixture
        .questionnaire(&mut tx, 1, 0, JobLanguage::EnUs)
        .await;
    let question = &template.content.questions[0];
    let id = fixture
        .staff()
        .send(
            &mut tx,
            fixture.application,
            SendSettings {
                template: template.id,
                time_limit_minutes: None,
                passing_score: Some(80),
                advance_to_stage_id: Some(fixture.target),
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let key = AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap();
    let token = key.issue(id.as_uuid(), 1);
    let session = runner::Runner {
        stage_entry: &fixture.stage_entry,
        pool: &fixture.pool,
        key: &key,
        token: &token,
        ip: "203.0.113.1".parse().unwrap(),
        lock_timeout: Duration::from_secs(10),
        origin: "https://example.test",
    };
    let notice = runner::current(
        session.pool,
        session.key,
        session.token,
        session.ip,
        session.lock_timeout,
        session.origin,
    )
    .await
    .unwrap()
    .notice;
    session
        .start(&fixture.queue, notice.version, &notice.sha256)
        .await
        .unwrap();

    let mut tx = fixture.transaction().await;
    if returned {
        use ats_core::ids::{ApplicationId, PipelineStageId};
        use ats_core::pipeline::applications::{self, Move, MoveItem};
        for (from, to, revision) in [
            (fixture.stage, fixture.target, 0),
            (fixture.target, fixture.stage, 1),
        ] {
            applications::move_stage(
                &mut tx,
                fixture.unit,
                Move {
                    job: None,
                    to_stage: PipelineStageId::from_uuid(to),
                    items: vec![MoveItem {
                        application: ApplicationId::from_uuid(fixture.application),
                        from_stage: PipelineStageId::from_uuid(from),
                        expected_revision: revision,
                    }],
                    moved_by: CreatedBy::User(fixture.actor).into(),
                    trace_id: None,
                    at: jiff::Timestamp::now(),
                    candidate_message_provenance: None,
                },
                &fixture.stage_entry,
            )
            .await
            .unwrap();
        }
        let history = ats_core::repo::applications::history(
            &mut tx,
            fixture.unit,
            ats_core::ids::JobId::from_uuid(fixture.job),
            fixture.application,
        )
        .await
        .unwrap();
        assert_eq!(history[0].to_stage_id, fixture.stage);
        assert_ne!(history[0].id.as_uuid(), fixture.transition);
    }
    if archived {
        testing::execute_plain(&mut tx, &format!(
            "UPDATE pipeline_stages SET archived_at=clock_timestamp() WHERE organization_id='{}' AND id='{}'",
            fixture.org, fixture.target
        )).await;
    }
    if held {
        testing::execute_plain(&mut tx, &format!(
            "UPDATE applications SET automations_held=true WHERE organization_id='{}' AND id='{}'",
            fixture.org, fixture.application
        )).await;
        if !archived {
            testing::execute_plain(
                &mut tx,
                &format!(
                    "UPDATE jobs SET status='closed',closed_at=clock_timestamp() WHERE organization_id='{}' AND id='{}'",
                    fixture.org, fixture.job
                ),
            )
            .await;
        }
    }
    let transitions = testing::count_rows(&mut tx, "stage_transitions").await;
    let runs = testing::count_rows(&mut tx, "stage_automation_runs").await;
    tx.commit().await.unwrap();
    let queued = testing::pipeline::queued_stage_entry_jobs(&fixture.pool).await;
    let answers = serde_json::from_value(json!({
        (question.id.to_string()): {"revision": 1, "option_id": question.options[0].id}
    }))
    .unwrap();
    session.submit(Some(answers)).await.unwrap();
    let mut tx = fixture.transaction().await;
    let result = ats_core::assessments::staff::detail(&mut tx, fixture.unit, id)
        .await
        .unwrap();
    assert_eq!(result.passed, Some(true));
    let expected = if returned {
        "stage_left"
    } else if archived {
        "target_unavailable"
    } else {
        "job_not_open"
    };
    assert_eq!(result.progression.as_deref(), Some(expected));
    let list =
        ats_core::assessments::staff::read(&mut tx, fixture.unit, Some(fixture.application), None)
            .await
            .unwrap();
    assert_eq!(list[0].passed, Some(true));
    assert_eq!(list[0].progression.as_deref(), Some(expected));
    assert_eq!(list[0].progression_transition_id, None);
    assert_eq!(
        testing::count_rows(&mut tx, "stage_transitions").await,
        transitions
    );
    assert_eq!(
        testing::count_rows(&mut tx, "stage_automation_runs").await,
        runs
    );
    assert_eq!(
        testing::pipeline::queued_stage_entry_jobs(&fixture.pool).await,
        queued
    );
    let stored = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    let row: serde_json::Value = serde_json::from_str(&stored[0]).unwrap();
    assert_eq!(row["progression"], expected);
    assert_eq!(row["passed"], true);
    assert!(row["progression_transition_id"].is_null());
    assert_eq!(result.progression_transition_id, None);
    tx.commit().await.unwrap();
}

mod progression {
    use super::*;
    use ats_core::assessments::{credential::AssessmentLinkKey, delivery, runner, staff};
    use ats_core::email::RecordingEmailSender;
    use ats_core::ids::{ApplicationId, JobId, PipelineStageId};
    use ats_core::pipeline::{
        applications::{self, Move, MoveItem},
        automations::{self, StageEntryInput},
        stages::{self, Automation, StagePatch},
    };
    use ats_core::repo;
    use serde_json::json;
    use std::sync::Arc;

    pub(super) async fn configure(f: &Fixture, stage: Uuid, name: &str, entries: Vec<Automation>) {
        let mut tx = f.transaction().await;
        stages::update(
            &mut tx,
            f.unit,
            JobId::from_uuid(f.job),
            PipelineStageId::from_uuid(stage),
            StagePatch {
                name: Some(Some(name.into())),
                after_stage_id: None,
                entry_automations: Some(entries),
                expected_entry_automations: None,
            },
            jiff::Timestamp::now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    fn assessment(template: AssessmentTemplateId, target: Option<Uuid>) -> Automation {
        Automation::SendAssessment {
            id: Uuid::new_v4(),
            template_id: template.as_uuid(),
            passing_score: target.map(|_| 70),
            advance_to_stage_id: target,
            expires_in_days: 7,
        }
    }

    pub(super) fn email() -> Automation {
        Automation::SendCandidateEmail {
            id: Uuid::new_v4(),
            subject: "Interview".into(),
            body: "Welcome to the interview.".into(),
        }
    }

    async fn enter(f: &Fixture, application: Uuid, stage: Uuid) -> Uuid {
        let mut tx = f.transaction().await;
        let moved = applications::move_stage(
            &mut tx,
            f.unit,
            Move {
                job: None,
                to_stage: PipelineStageId::from_uuid(stage),
                items: vec![MoveItem {
                    application: ApplicationId::from_uuid(application),
                    from_stage: PipelineStageId::from_uuid(f.stage),
                    expected_revision: 0,
                }],
                moved_by: CreatedBy::User(f.actor).into(),
                trace_id: None,
                at: jiff::Timestamp::now(),
                candidate_message_provenance: None,
            },
            &f.stage_entry,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        moved.transitions[0].as_uuid()
    }

    async fn dispatch(f: &Fixture, transition: Uuid, sender: &RecordingEmailSender, enabled: bool) {
        let clock = ats_core::ai::ManualClock::new(jiff::Timestamp::now());
        let delivery = automations::Delivery {
            assessments: enabled.then_some(&f.queue as &dyn ats_core::queue::AssessmentQueue),
            sender: Some(sender),
            clock: &clock,
            public_origin: Some("https://example.test"),
            lock_timeout: Duration::from_secs(10),
            send_deadline: Duration::from_secs(5),
            monotonic: &std::time::Instant::now,
        };
        let input = StageEntryInput {
            organization_id: f.org.as_uuid(),
            transition_id: transition,
        };
        automations::run_transition(&f.pool, &delivery, input)
            .await
            .unwrap();
    }

    pub(super) async fn open_job(f: &Fixture) -> Uuid {
        let mut tx = f.transaction().await;
        testing::execute_plain(&mut tx, &format!(
            "UPDATE jobs SET status='open',opened_at=now(),approved_title=title WHERE organization_id='{}' AND id='{}'",
            f.org, f.job
        )).await;
        tx.commit().await.unwrap();
        let stages = testing::snapshot(&f.pool, "pipeline_stages").await;
        let stage = stages
            .iter()
            .map(|row| serde_json::from_str::<serde_json::Value>(row).unwrap())
            .find(|row| row["default_key"] == "screening")
            .unwrap();
        serde_json::from_value(stage["id"].clone()).unwrap()
    }

    #[tokio::test]
    async fn guard_rechecks_current_rules_in_both_languages_and_the_job_pack() {
        use ats_core::country_packs::{CountryPackRegistry, job_rules};
        let baseline = CountryPackRegistry::baseline_job_rules();
        let us = CountryPackRegistry::for_country(CountryCode::parse("US").unwrap());
        for language in JobLanguage::ALL {
            let f = Fixture::new().await;
            let mut tx = f.transaction().await;
            let template = f.questionnaire(&mut tx, 1, 0, JobLanguage::EnUs).await;
            tx.commit().await.unwrap();
            configure(
                &f,
                f.target,
                "Interview",
                vec![assessment(template.id, None)],
            )
            .await;
            let transition = enter(&f, f.application, f.target).await;
            let mut tx = f.transaction().await;
            testing::execute_plain(&mut tx, &format!(
                "UPDATE jobs SET location_country_code='US' WHERE organization_id='{}' AND id='{}'", f.org, f.job
            )).await;
            tx.commit().await.unwrap();
            let mut files = *us.job_rule_files();
            let mut phrases = files.phrases.to_vec();
            let phrase = phrases
                .iter_mut()
                .find(|(lang, _)| lang == language)
                .unwrap();
            phrase.1.text = Box::leak(
                format!("{}\nus.knockout.disability\tSkills\n", phrase.1.text).into_boxed_str(),
            );
            files.phrases = Box::leak(phrases.into_boxed_slice());
            let updated = job_rules::parse(us.id(), &files, Some(baseline));
            let sender = RecordingEmailSender::new();
            ats_core::jobs::guardrail::with_additional_text_rules(
                updated,
                dispatch(&f, transition, &sender, true),
            )
            .await;
            let mut tx = f.transaction().await;
            let runs = repo::stage_automation_runs::summaries(&mut tx, f.unit, f.application)
                .await
                .unwrap();
            assert_eq!(runs[0].status, "skipped");
            assert_eq!(runs[0].outcome_code.as_deref(), Some("compliance_blocked"));
            assert!(
                templates::get(&mut tx, f.unit, template.id)
                    .await
                    .unwrap()
                    .is_some()
            );
            assert_eq!(
                testing::count_rows(&mut tx, "assessment_submissions").await,
                0
            );
            tx.commit().await.unwrap();
            assert!(sender.sent().is_empty());
        }
    }

    #[tokio::test]
    async fn missing_key_leaves_the_run_uncharged_and_ordinary_mail_still_sends() {
        let f = Fixture::new().await;
        let sender = RecordingEmailSender::new();
        configure(
            &f,
            f.target,
            "Interview",
            vec![email(), assessment(f.template, None)],
        )
        .await;
        let transition = enter(&f, f.application, f.target).await;
        dispatch(&f, transition, &sender, false).await;
        let rows = testing::snapshot(&f.pool, "stage_automation_runs").await;
        let run = rows
            .iter()
            .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap())
            .find(|v| v["automation_json"]["type"] == "send_assessment")
            .unwrap();
        assert_eq!(run["status"], "pending");
        assert_eq!(run["attempts"], 0);
        assert!(run["claim_token"].is_null());
        assert!(
            testing::snapshot(&f.pool, "assessment_submissions")
                .await
                .is_empty()
        );
        assert_eq!(sender.sent().len(), 1);
        dispatch(&f, transition, &sender, true).await;
        dispatch(&f, transition, &sender, true).await;
        assert_eq!(
            testing::snapshot(&f.pool, "assessment_submissions")
                .await
                .len(),
            1
        );
        assert_eq!(sender.sent().len(), 1);
    }

    #[tokio::test]
    async fn stage_entry_respects_held_stale_archived_duplicate_and_email_free_cases() {
        for case in [
            "held",
            "stage_left",
            "template_archived",
            "already_sent",
            "no_email",
        ] {
            let f = Fixture::new().await;
            let sender = RecordingEmailSender::new();
            configure(
                &f,
                f.target,
                "Interview",
                vec![assessment(f.template, None)],
            )
            .await;
            let mut tx = f.transaction().await;
            match case {
                "held" => testing::execute_plain(&mut tx, &format!(
                    "UPDATE applications SET automations_held=true WHERE organization_id='{}' AND id='{}'", f.org, f.application
                )).await,
                "no_email" => testing::execute_plain(&mut tx, &format!(
                    "UPDATE candidates SET email=NULL, linkedin_url='https://www.linkedin.com/in/example' WHERE organization_id='{}' AND id='{}'", f.org, f.candidate
                )).await,
                "already_sent" => { f.send(&mut tx).await.unwrap(); },
                _ => {}
            }
            tx.commit().await.unwrap();
            let transition = enter(&f, f.application, f.target).await;
            if case == "held" {
                assert!(
                    testing::snapshot(&f.pool, "stage_automation_runs")
                        .await
                        .is_empty()
                );
                assert!(
                    testing::pipeline::queued_stage_entry_jobs(&f.pool)
                        .await
                        .is_empty()
                );
                continue;
            }
            let mut tx = f.transaction().await;
            if case == "template_archived" {
                templates::archive(&mut tx, f.unit, f.template, jiff::Timestamp::now())
                    .await
                    .unwrap();
            }
            if case == "stage_left" {
                applications::move_stage(
                    &mut tx,
                    f.unit,
                    Move {
                        job: None,
                        to_stage: PipelineStageId::from_uuid(f.stage),
                        items: vec![MoveItem {
                            application: ApplicationId::from_uuid(f.application),
                            from_stage: PipelineStageId::from_uuid(f.target),
                            expected_revision: 1,
                        }],
                        moved_by: CreatedBy::User(f.actor).into(),
                        trace_id: None,
                        at: jiff::Timestamp::now(),
                        candidate_message_provenance: None,
                    },
                    &f.stage_entry,
                )
                .await
                .unwrap();
            }
            tx.commit().await.unwrap();
            dispatch(&f, transition, &sender, true).await;
            let mut tx = f.transaction().await;
            let runs = repo::stage_automation_runs::summaries(&mut tx, f.unit, f.application)
                .await
                .unwrap();
            assert_eq!(runs.len(), 1);
            let list = staff::read(&mut tx, f.unit, Some(f.application), None)
                .await
                .unwrap();
            if case == "no_email" {
                assert_eq!(runs[0].status, "sent");
                assert_eq!(runs[0].outcome_code, None);
                assert_eq!(list.len(), 1);
                assert_eq!(list[0].invitation_email, "no_email");
                assert!(testing::system_scalar(&f.pool, "SELECT input::text FROM underway.task WHERE task_queue_name='assessments.invitation_email'").await.is_none());
            } else {
                assert_eq!(runs[0].status, "skipped");
                assert_eq!(runs[0].outcome_code.as_deref(), Some(case));
                assert_eq!(list.len(), usize::from(case == "already_sent"));
            }
            tx.commit().await.unwrap();
            assert!(sender.sent().is_empty());
        }
    }

    struct Attempt {
        key: AssessmentLinkKey,
        token: String,
        id: AssessmentSubmissionId,
        template: templates::Template,
    }

    impl Attempt {
        fn runner<'a>(&'a self, f: &'a Fixture) -> runner::Runner<'a> {
            runner::Runner {
                pool: &f.pool,
                key: &self.key,
                token: &self.token,
                ip: "203.0.113.1".parse().unwrap(),
                lock_timeout: Duration::from_secs(10),
                origin: "https://example.test",
                stage_entry: &f.stage_entry,
            }
        }

        fn answers(
            &self,
            correct: bool,
            knockout: Option<bool>,
        ) -> ats_core::assessments::scoring::Answers {
            let mut answers = serde_json::Map::new();
            for (index, question) in self.template.content.questions.iter().enumerate() {
                let option = if index == 0 {
                    !correct
                } else if let Some(flag) = knockout {
                    flag
                } else {
                    continue;
                };
                answers.insert(
                    question.id.to_string(),
                    json!({"revision":1,"option_id":question.options[usize::from(option)].id}),
                );
            }
            serde_json::from_value(answers.into()).unwrap()
        }
    }

    async fn start(f: &Fixture, threshold: i64, knockouts: usize) -> Attempt {
        open_job(f).await;
        configure(
            f,
            f.target,
            "Interview",
            vec![email(), assessment(f.template, None)],
        )
        .await;
        let mut tx = f.transaction().await;
        let template = f
            .questionnaire(&mut tx, 1, knockouts, JobLanguage::EnUs)
            .await;
        let id = f
            .staff()
            .send(
                &mut tx,
                f.application,
                SendSettings {
                    template: template.id,
                    time_limit_minutes: Some(1),
                    passing_score: Some(threshold),
                    advance_to_stage_id: Some(f.target),
                    expires_in_days: None,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        begin(f, id, template).await
    }

    async fn begin(
        f: &Fixture,
        id: AssessmentSubmissionId,
        template: templates::Template,
    ) -> Attempt {
        let key = AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap();
        let attempt = Attempt {
            token: key.issue(id.as_uuid(), 1),
            id,
            key,
            template,
        };
        let session = attempt.runner(f);
        let notice = runner::current(
            session.pool,
            session.key,
            session.token,
            session.ip,
            session.lock_timeout,
            session.origin,
        )
        .await
        .unwrap()
        .notice;
        session
            .start(&f.queue, notice.version, &notice.sha256)
            .await
            .unwrap();
        attempt
    }

    #[tokio::test]
    async fn a_run_sends_when_its_progression_settings_are_no_longer_valid() {
        for case in ["archived", "reordered", "unscored"] {
            let f = Fixture::new().await;
            let screening = open_job(&f).await;
            let rows = testing::snapshot(&f.pool, "pipeline_stages").await;
            let offer: Uuid = rows
                .iter()
                .map(|row| serde_json::from_str::<serde_json::Value>(row).unwrap())
                .find(|row| row["default_key"] == "offer")
                .map(|row| serde_json::from_value(row["id"].clone()).unwrap())
                .unwrap();
            let mut tx = f.transaction().await;
            let template = f.questionnaire(&mut tx, 1, 1, JobLanguage::EnUs).await;
            tx.commit().await.unwrap();
            configure(
                &f,
                f.target,
                "Interview",
                vec![assessment(template.id, Some(offer))],
            )
            .await;
            let mut tx = f.transaction().await;
            let job = JobId::from_uuid(f.job);
            let target = PipelineStageId::from_uuid(offer);
            let now = jiff::Timestamp::now();
            let template = match case {
                "archived" => {
                    stages::archive(&mut tx, f.unit, job, target, now)
                        .await
                        .unwrap();
                    template
                }
                "reordered" => {
                    let patch = StagePatch {
                        name: None,
                        after_stage_id: Some(Some(PipelineStageId::from_uuid(screening))),
                        entry_automations: None,
                        expected_entry_automations: None,
                    };
                    stages::update(&mut tx, f.unit, job, target, patch, now)
                        .await
                        .unwrap();
                    template
                }
                _ => {
                    let knockout = &template.content.questions[1];
                    let question = templates::QuestionInput {
                        id: Some(knockout.id.as_uuid()),
                        kind: templates::QuestionType::SingleChoice,
                        prompt: knockout.prompt.clone(),
                        points: 0,
                        options: knockout
                            .options
                            .iter()
                            .map(|option| templates::ChoiceInput {
                                id: Some(option.id.as_uuid()),
                                label: option.label.clone(),
                                correct: false,
                            })
                            .collect(),
                        disqualifying_option_ids: Some(vec![knockout.options[1].id.as_uuid()]),
                    };
                    templates::update(
                        &mut tx,
                        f.unit,
                        CountryCode::parse("BR").unwrap(),
                        template.id,
                        templates::TemplatePatch {
                            title: None,
                            language: None,
                            instructions: None,
                            time_limit_minutes: None,
                            questions: Some(vec![question]),
                        },
                        now,
                    )
                    .await
                    .unwrap()
                    .0
                }
            };
            tx.commit().await.unwrap();

            let transition = enter(&f, f.application, f.target).await;
            let sender = RecordingEmailSender::new();
            dispatch(&f, transition, &sender, true).await;

            let mut tx = f.transaction().await;
            let runs = repo::stage_automation_runs::summaries(&mut tx, f.unit, f.application)
                .await
                .unwrap();
            assert_eq!(runs[0].status, "sent", "{case}");
            assert_eq!(runs[0].outcome_code, None, "{case}");
            let sent = staff::read(&mut tx, f.unit, Some(f.application), None)
                .await
                .unwrap();
            assert_eq!(sent.len(), 1, "{case}");
            let kept = case != "unscored";
            assert_eq!(sent[0].passing_score, kept.then_some(70), "{case}");
            assert_eq!(sent[0].advance_to_stage_id, kept.then_some(offer), "{case}");
            if case == "archived" {
                let manual = f
                    .staff()
                    .send(
                        &mut tx,
                        f.application,
                        SendSettings {
                            template: template.id,
                            time_limit_minutes: None,
                            passing_score: Some(70),
                            advance_to_stage_id: Some(offer),
                            expires_in_days: None,
                        },
                    )
                    .await;
                assert!(matches!(
                    manual,
                    Err(staff::StaffError::Invalid(
                        "/advance_to_stage_id",
                        "assessment.target_not_forward"
                    ))
                ));
            }
            tx.commit().await.unwrap();

            let attempt = begin(&f, AssessmentSubmissionId::from_uuid(sent[0].id), template).await;
            let knockout = (case == "unscored").then_some(false);
            let answers = attempt.answers(true, if kept { Some(false) } else { knockout });
            attempt.runner(&f).submit(Some(answers)).await.unwrap();
            let mut tx = f.transaction().await;
            let detail = staff::detail(&mut tx, f.unit, attempt.id).await.unwrap();
            assert_eq!(
                detail.progression.as_deref(),
                kept.then_some("target_unavailable"),
                "{case}"
            );
            assert_eq!(testing::count_rows(&mut tx, "stage_transitions").await, 2);
            tx.commit().await.unwrap();
        }
    }

    #[tokio::test]
    async fn corrected_recipient_parks_both_runs_until_the_original_address_returns() {
        let f = Fixture::new().await;
        let attempt = start(&f, 70, 0).await;
        attempt
            .runner(&f)
            .submit(Some(attempt.answers(true, None)))
            .await
            .unwrap();
        let mut tx = f.transaction().await;
        let advanced = staff::detail(&mut tx, f.unit, attempt.id)
            .await
            .unwrap()
            .progression_transition_id
            .unwrap();
        f.correct(&mut tx, "replacement@example.test").await;
        tx.commit().await.unwrap();
        let sender = RecordingEmailSender::new();
        dispatch(&f, advanced, &sender, true).await;
        assert!(sender.sent().is_empty());
        assert_eq!(
            testing::snapshot(&f.pool, "assessment_submissions")
                .await
                .len(),
            1
        );
        let mut tx = f.transaction().await;
        let runs = repo::stage_automation_runs::summaries(&mut tx, f.unit, f.application)
            .await
            .unwrap();
        assert_eq!(runs.len(), 2);
        assert!(runs.iter().all(|run| run.status == "pending"));
        f.correct(&mut tx, "first@example.test").await;
        tx.commit().await.unwrap();
        dispatch(&f, advanced, &sender, true).await;
        assert_eq!(sender.sent().len(), 1);
        assert_eq!(
            testing::snapshot(&f.pool, "assessment_submissions")
                .await
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn void_stops_both_runs_even_after_the_worker_reads_the_transition() {
        for concurrent in [false, true] {
            let f = Fixture::new().await;
            let attempt = start(&f, 70, 0).await;
            attempt
                .runner(&f)
                .submit(Some(attempt.answers(true, None)))
                .await
                .unwrap();
            let mut tx = f.transaction().await;
            let advanced = staff::detail(&mut tx, f.unit, attempt.id)
                .await
                .unwrap()
                .progression_transition_id
                .unwrap();
            f.staff()
                .void(&mut tx, attempt.id, VoidReason::Other)
                .await
                .unwrap();
            let sender = RecordingEmailSender::new();
            if concurrent {
                let pid = testing::backend_pid(&mut tx).await;
                let release = async {
                    testing::until_waiters_on(&f.pool, pid, 1).await;
                    tx.commit().await.unwrap();
                };
                tokio::time::timeout(Duration::from_secs(10), async {
                    tokio::join!(dispatch(&f, advanced, &sender, true), release);
                })
                .await
                .unwrap();
            } else {
                tx.commit().await.unwrap();
                dispatch(&f, advanced, &sender, true).await;
            }
            let mut tx = f.transaction().await;
            let runs = repo::stage_automation_runs::summaries(&mut tx, f.unit, f.application)
                .await
                .unwrap();
            assert_eq!(runs.len(), 2);
            for run in runs {
                assert_eq!(run.status, "skipped");
                assert_eq!(run.outcome_code.as_deref(), Some("result_voided"));
            }
            let list = staff::read(&mut tx, f.unit, Some(f.application), None)
                .await
                .unwrap();
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].progression.as_deref(), Some("voided"));
            let detail = staff::detail(&mut tx, f.unit, attempt.id).await.unwrap();
            assert_eq!(detail.progression.as_deref(), Some("voided"));
            assert_eq!(detail.progression_transition_id, Some(advanced));
            let history = repo::applications::history(
                &mut tx,
                f.unit,
                JobId::from_uuid(f.job),
                f.application,
            )
            .await
            .unwrap();
            assert_eq!(history[0].to_stage_id, f.target);
            assert_eq!(history[0].moved_by, json!({"kind":"automated","id":null}));
            tx.commit().await.unwrap();
            assert!(sender.sent().is_empty());
            let stored = testing::snapshot(&f.pool, "assessment_submissions").await;
            let row: serde_json::Value = serde_json::from_str(&stored[0]).unwrap();
            assert_eq!(row["progression"], "advanced");
            assert_eq!(row["progression_transition_id"], advanced.to_string());
        }
    }

    #[tokio::test]
    async fn move_and_archive_serialize_with_finalization_in_both_orders() {
        for archive in [false, true] {
            for finish_first in [false, true] {
                let f = Fixture::new().await;
                let attempt = start(&f, 70, 0).await;
                let session = attempt.runner(&f);
                let mut gate = f.transaction().await;
                // Queue the contenders on their first shared lock, in a known order.
                let lock = if archive {
                    format!(
                        "SELECT id FROM jobs WHERE organization_id='{}' AND id='{}' FOR UPDATE",
                        f.org, f.job
                    )
                } else {
                    format!(
                        "SELECT id FROM candidates WHERE organization_id='{}' AND id='{}' FOR UPDATE",
                        f.org, f.candidate
                    )
                };
                testing::execute_plain(&mut gate, &lock).await;
                let pid = testing::backend_pid(&mut gate).await;
                let finish = async {
                    if !finish_first {
                        testing::until_waiters_on(&f.pool, pid, 1).await;
                    }
                    session
                        .submit(Some(attempt.answers(true, None)))
                        .await
                        .unwrap();
                };
                let change = async {
                    if finish_first {
                        testing::until_waiters_on(&f.pool, pid, 1).await;
                    }
                    let mut tx = f.transaction().await;
                    if archive {
                        let result = stages::archive(
                            &mut tx,
                            f.unit,
                            JobId::from_uuid(f.job),
                            PipelineStageId::from_uuid(f.target),
                            jiff::Timestamp::now(),
                        )
                        .await;
                        if finish_first {
                            assert!(matches!(result, Err(stages::StageError::Conflict(_))));
                        } else {
                            result.unwrap();
                        }
                    } else {
                        let result = applications::move_stage(
                            &mut tx,
                            f.unit,
                            Move {
                                job: None,
                                to_stage: PipelineStageId::from_uuid(f.target),
                                items: vec![MoveItem {
                                    application: ApplicationId::from_uuid(f.application),
                                    from_stage: PipelineStageId::from_uuid(f.stage),
                                    expected_revision: 0,
                                }],
                                moved_by: CreatedBy::User(f.actor).into(),
                                trace_id: None,
                                at: jiff::Timestamp::now(),
                                candidate_message_provenance: None,
                            },
                            &f.stage_entry,
                        )
                        .await;
                        if finish_first {
                            assert!(matches!(
                                result,
                                Err(applications::ApplicationError::Stale(_))
                            ));
                        } else {
                            result.unwrap();
                        }
                    }
                    tx.commit().await.unwrap();
                };
                let release = async {
                    testing::until_waiters_on(&f.pool, pid, 2).await;
                    gate.commit().await.unwrap();
                };
                tokio::time::timeout(Duration::from_secs(10), async {
                    tokio::join!(finish, change, release);
                })
                .await
                .unwrap();
                let mut tx = f.transaction().await;
                let detail = staff::detail(&mut tx, f.unit, attempt.id).await.unwrap();
                let expected = if finish_first {
                    "advanced"
                } else if archive {
                    "target_unavailable"
                } else {
                    "stage_left"
                };
                assert_eq!(detail.progression.as_deref(), Some(expected));
                let history = repo::applications::history(
                    &mut tx,
                    f.unit,
                    JobId::from_uuid(f.job),
                    f.application,
                )
                .await
                .unwrap();
                assert_eq!(history.len(), if archive && !finish_first { 1 } else { 2 });
                assert_eq!(
                    history[0].to_stage_id,
                    if archive && !finish_first {
                        f.stage
                    } else {
                        f.target
                    }
                );
                assert_eq!(
                    testing::count_rows(&mut tx, "stage_automation_runs").await,
                    if archive && !finish_first { 0 } else { 2 }
                );
                tx.commit().await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn failed_enqueue_rolls_back_the_whole_finalization() {
        let f = Fixture::new().await;
        let attempt = start(&f, 70, 0).await;
        testing::system_execute(&f.pool, "ALTER TABLE underway.task ADD CONSTRAINT reject_stage_entry CHECK (task_queue_name <> 'pipeline.stage_entry')").await;
        let before = f.effects().await;
        assert!(matches!(
            attempt
                .runner(&f)
                .submit(Some(attempt.answers(true, None)))
                .await,
            Err(runner::RunnerError::Database(_))
        ));
        assert_eq!(f.effects().await, before);
        let mut tx = f.transaction().await;
        assert_eq!(testing::count_rows(&mut tx, "stage_transitions").await, 1);
        assert_eq!(
            testing::count_rows(&mut tx, "stage_automation_runs").await,
            0
        );
        assert_eq!(
            staff::detail(&mut tx, f.unit, attempt.id)
                .await
                .unwrap()
                .status,
            "started"
        );
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn ordered_outcomes_survive_staff_reads_and_are_erased_without_audit_disclosure() {
        for case in [
            "incomplete",
            "empty",
            "knockout",
            "not_passed",
            "stage_left",
            "target_unavailable",
            "draft",
            "pending_approval",
            "closed",
            "filled",
            "held",
            "advanced",
        ] {
            let f = Fixture::new().await;
            let attempt = start(
                &f,
                if case == "empty" { 0 } else { 70 },
                usize::from(matches!(case, "incomplete" | "knockout")),
            )
            .await;
            let mut tx = f.transaction().await;
            let expected = match case {
                "draft" | "pending_approval" | "closed" | "filled" => {
                    testing::execute_plain(&mut tx, &format!(
                        "UPDATE jobs SET status='{case}', closed_at=CASE WHEN '{case}'='closed' THEN now() END,
                        filled_at=CASE WHEN '{case}'='filled' THEN now() END WHERE organization_id='{}' AND id='{}'", f.org, f.job
                    )).await;
                    "job_not_open"
                }
                "held" => {
                    testing::execute_plain(&mut tx, &format!("UPDATE applications SET automations_held=true WHERE organization_id='{}' AND id='{}'", f.org, f.application)).await;
                    case
                }
                "target_unavailable" => {
                    stages::archive(
                        &mut tx,
                        f.unit,
                        JobId::from_uuid(f.job),
                        PipelineStageId::from_uuid(f.target),
                        jiff::Timestamp::now(),
                    )
                    .await
                    .unwrap();
                    case
                }
                "empty" => "incomplete",
                _ => case,
            };
            tx.commit().await.unwrap();
            if case == "stage_left" {
                enter(&f, f.application, f.target).await;
            }
            let session = attempt.runner(&f);
            if case == "empty" {
                let late = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(120);
                assert!(matches!(
                    runner::at_test_time(late, session.submit(None)).await,
                    Err(runner::RunnerError::TimeOver)
                ));
            } else {
                session
                    .submit(Some(attempt.answers(
                        case != "not_passed",
                        (case == "knockout").then_some(true),
                    )))
                    .await
                    .unwrap();
            }
            let mut tx = f.transaction().await;
            let detail = staff::detail(&mut tx, f.unit, attempt.id).await.unwrap();
            let list = staff::read(&mut tx, f.unit, Some(f.application), None)
                .await
                .unwrap();
            for result in [&detail, &list[0]] {
                assert_eq!(result.progression.as_deref(), Some(expected), "{case}");
                assert_eq!(
                    result.progression_transition_id.is_some(),
                    case == "advanced"
                );
                if expected == "incomplete" {
                    assert_eq!(result.passed, None);
                }
            }
            let moved = matches!(case, "advanced" | "stage_left");
            assert_eq!(
                testing::count_rows(&mut tx, "stage_transitions").await,
                1 + i64::from(moved)
            );
            assert_eq!(
                testing::count_rows(&mut tx, "stage_automation_runs").await,
                2 * i64::from(moved)
            );
            tx.commit().await.unwrap();
            let stored = testing::snapshot(&f.pool, "assessment_submissions").await;
            let row: serde_json::Value = serde_json::from_str(&stored[0]).unwrap();
            assert_eq!(row["progression"], expected);
            let transition = row["progression_transition_id"].clone();
            assert_eq!(transition.is_string(), case == "advanced");
            let erasure =
                ats_core::privacy::erasure::Erasure::new(f.pool.clone(), testing::digest_keys());
            erasure.prepare().await.unwrap();
            let mut tx = f.transaction().await;
            erasure
                .erase(
                    &mut tx,
                    &CandidateRef {
                        business_unit_id: f.unit,
                        candidate_id: f.candidate,
                        at: jiff::Timestamp::now(),
                    },
                    ats_core::privacy::erasure::Requester::Staff(f.actor),
                    None,
                )
                .await
                .unwrap();
            let detail = staff::detail(&mut tx, f.unit, attempt.id).await.unwrap();
            let list = staff::read(&mut tx, f.unit, Some(f.application), None)
                .await
                .unwrap();
            for result in [&detail, &list[0]] {
                assert_eq!(result.progression.as_deref(), Some("erased"));
                assert_eq!(json!(result.progression_transition_id), transition);
                assert_eq!(result.passed, None);
            }
            if case == "advanced" {
                let history = repo::applications::history(
                    &mut tx,
                    f.unit,
                    JobId::from_uuid(f.job),
                    f.application,
                )
                .await
                .unwrap();
                assert_eq!(history[0].moved_by, json!({"kind":"automated","id":null}));
            }
            tx.commit().await.unwrap();
            let stored = testing::snapshot(&f.pool, "assessment_submissions").await;
            let row: serde_json::Value = serde_json::from_str(&stored[0]).unwrap();
            assert_eq!(row["progression"], "erased");
            assert_eq!(row["progression_transition_id"], transition);
            let audit = testing::snapshot(&f.pool, "audit_logs").await;
            assert!(
                audit
                    .iter()
                    .filter(|row| row.contains(&attempt.id.to_string()))
                    .all(|row| !row.contains(expected))
            );
        }
    }

    async fn invite(f: &Fixture, transition: Uuid, key: &AssessmentLinkKey) -> String {
        let jobs = testing::system_scalar(&f.pool, &format!(
            "SELECT json_agg(input->'step_input')::text FROM underway.task WHERE task_queue_name='assessments.invitation_email'
            AND input->'step_input'->>'submission_id' IN (SELECT id::text FROM assessment_submissions WHERE organization_id='{}' AND invited_transition_id='{transition}')", f.org
        )).await.unwrap();
        let jobs: Vec<ats_core::queue::AssessmentInvitation> = serde_json::from_str(&jobs).unwrap();
        assert_eq!(jobs.len(), 1);
        let sender = Arc::new(RecordingEmailSender::new());
        let route = delivery::Route::for_test("test", "sender@example.test", sender.clone());
        let delivery = delivery::Delivery {
            pool: &f.pool,
            key: Some(key),
            origin: "https://example.test",
            route: &route,
        };
        assert_eq!(
            delivery.deliver(jobs[0]).await.unwrap(),
            delivery::Outcome::Sent
        );
        let messages = sender.sent();
        assert_eq!(messages.len(), 1);
        messages[0]
            .email
            .text_body()
            .split_once("#token=")
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned()
    }

    #[tokio::test]
    async fn two_candidates_open_their_invitation_and_only_eighty_percent_advances() {
        let f = Fixture::new().await;
        let test_stage = open_job(&f).await;
        let other = testing::insert_candidate(
            &f.pool,
            f.org,
            f.unit,
            f.actor,
            "Second Candidate",
            "second@example.test",
            jiff::Timestamp::now(),
        )
        .await;
        let second = Uuid::new_v4();
        let mut tx = f.transaction().await;
        testing::execute_plain(&mut tx, &format!(
            "INSERT INTO applications (id,organization_id,business_unit_id,job_id,candidate_id,current_stage_id,stage_entered_at,source,created_by,created_at,updated_at)
             SELECT '{second}',organization_id,business_unit_id,job_id,'{other}',current_stage_id,stage_entered_at,source,created_by,created_at,updated_at
             FROM applications WHERE organization_id='{}' AND id='{}'", f.org, f.application
        )).await;
        testing::execute_plain(&mut tx, &format!(
            "INSERT INTO stage_transitions (id,organization_id,business_unit_id,job_id,application_id,to_stage_id,moved_by,moved_at)
             SELECT gen_random_uuid(),organization_id,business_unit_id,job_id,'{second}',to_stage_id,moved_by,moved_at
             FROM stage_transitions WHERE organization_id='{}' AND id='{}'", f.org, f.transition
        )).await;
        let template = f.questionnaire(&mut tx, 5, 0, JobLanguage::EnUs).await;
        tx.commit().await.unwrap();
        configure(
            &f,
            test_stage,
            "Technical test",
            vec![assessment(template.id, Some(f.target))],
        )
        .await;
        configure(&f, f.target, "Interview", vec![email()]).await;
        let sender = RecordingEmailSender::new();
        let key = AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap();
        for (application, correct, expected, stage) in [
            (f.application, 4, "advanced", f.target),
            (second, 3, "not_passed", test_stage),
        ] {
            let transition = enter(&f, application, test_stage).await;
            dispatch(&f, transition, &sender, true).await;
            dispatch(&f, transition, &sender, true).await;
            let token = invite(&f, transition, &key).await;
            let runner = runner::Runner {
                pool: &f.pool,
                key: &key,
                token: &token,
                ip: "203.0.113.1".parse().unwrap(),
                lock_timeout: Duration::from_secs(10),
                origin: "https://example.test",
                stage_entry: &f.stage_entry,
            };
            let notice = runner::current(
                runner.pool,
                runner.key,
                runner.token,
                runner.ip,
                runner.lock_timeout,
                runner.origin,
            )
            .await
            .unwrap()
            .notice;
            let started = runner
                .start(&f.queue, notice.version, &notice.sha256)
                .await
                .unwrap();
            let mut answers = serde_json::Map::new();
            for (index, item) in started.items.unwrap().into_iter().enumerate() {
                let ats_core::assessments::runner_items::RunnerItem::Question {
                    id, options, ..
                } = item
                else {
                    panic!("expected question")
                };
                answers.insert(
                    id.to_string(),
                    json!({"revision":1,"option_id":options[usize::from(index >= correct)].id}),
                );
            }
            runner
                .submit(Some(serde_json::from_value(answers.into()).unwrap()))
                .await
                .unwrap();
            let mut tx = f.transaction().await;
            let list = staff::read(&mut tx, f.unit, Some(application), None)
                .await
                .unwrap();
            assert_eq!(list.len(), 1);
            let result = &list[0];
            assert_eq!(result.progression.as_deref(), Some(expected));
            assert_eq!(result.earned_points, Some(correct as i32));
            assert_eq!(result.total_points, Some(5));
            let history =
                repo::applications::history(&mut tx, f.unit, JobId::from_uuid(f.job), application)
                    .await
                    .unwrap();
            assert_eq!(history[0].to_stage_id, stage);
            let runs = repo::stage_automation_runs::summaries(&mut tx, f.unit, application)
                .await
                .unwrap();
            let issuance = runs
                .iter()
                .find(|run| run.transition_id == transition)
                .unwrap();
            assert_eq!(issuance.status, "sent");
            assert_eq!(
                result.invited_by,
                json!({"kind":"automation","id":issuance.id})
            );
            tx.commit().await.unwrap();
            if let Some(advanced) = result.progression_transition_id {
                assert_eq!(advanced, history[0].id.as_uuid());
                assert_eq!(
                    history[0].moved_by,
                    json!({"kind":"assessment","id":result.id})
                );
                assert_eq!(history.len(), 3);
                assert_eq!(runs.len(), 2);
                dispatch(&f, advanced, &sender, true).await;
                dispatch(&f, advanced, &sender, true).await;
            } else {
                assert_eq!(history.len(), 2);
                assert_eq!(runs.len(), 1);
            }
        }
        assert_eq!(sender.sent().len(), 1);
        assert_eq!(sender.sent()[0].email.subject(), "Interview");
    }
}
