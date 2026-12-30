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

struct Fixture {
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    actor: UserId,
    application: Uuid,
    job: Uuid,
    candidate: ats_core::ids::CandidateId,
    target: Uuid,
    template: AssessmentTemplateId,
    queue: Producer,
    _database: TestDatabase,
}

impl Fixture {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, unit) = testing::create_organization(&pool, "assessment-staff").await;
        let actor = UserId::new();
        let at = "2026-01-01T00:00:00Z".parse().unwrap();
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
            pool,
            org,
            unit,
            actor,
            application: application.application_id,
            job: application.job_id,
            candidate,
            target: application.interview_stage_id,
            template: template.id,
            queue,
            _database: database,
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
        let now = jiff::Timestamp::now();
        let (_, token) = testing::insert_portal_session(
            &self.pool,
            self.org,
            self.unit,
            self.candidate,
            "assessment-export@ats.veytor.test",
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

    async fn export(
        &self,
        audience: &ExportAudience,
    ) -> Result<serde_json::Value, export::ExportError> {
        let mut tx = self.transaction().await;
        let at = jiff::Timestamp::now();
        let reference = CandidateRef {
            business_unit_id: self.unit,
            candidate_id: self.candidate,
            at,
        };
        let actor = match audience {
            ExportAudience::Candidate(_) => Actor::Candidate(self.candidate),
            ExportAudience::Staff(staff) => Actor::User(staff.user_id()),
        };
        let (_, document) = export::begin(
            &mut tx,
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
                clock: &ats_core::ai::SystemClock,
                white_label_rpo: false,
                share_grant: None,
            },
        )
        .await?;
        tx.commit().await.unwrap();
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
    let owner = testing::insert_user(
        &fixture.pool,
        fixture.org,
        "owner@example.test",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    let token = testing::insert_session(&fixture.pool, fixture.org, owner, at).await;
    let (_, staff) = ats_core::auth::sessions::resolve(&fixture.pool, &token, at)
        .await
        .unwrap()
        .unwrap();
    let staff = ExportAudience::Staff(staff.unwrap());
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
async fn export_counts_answered_questions_and_never_exposes_the_key() {
    use templates::{ChoiceInput, QuestionInput, QuestionType};
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let questions = (0..5)
        .map(|index| {
            let wrong = Uuid::new_v4();
            QuestionInput {
                id: None,
                kind: QuestionType::SingleChoice,
                prompt: format!("Question {index}"),
                points: if index < 3 { 1 } else { 0 },
                options: vec![
                    ChoiceInput {
                        id: None,
                        label: "First".into(),
                        correct: index < 3,
                    },
                    ChoiceInput {
                        id: Some(wrong),
                        label: "Second".into(),
                        correct: false,
                    },
                ],
                disqualifying_option_ids: (index >= 3).then_some(vec![wrong]),
            }
        })
        .collect();
    let template = templates::create(
        &mut tx,
        fixture.unit,
        CountryCode::parse("BR").unwrap(),
        TemplateKind::Questionnaire,
        TemplateInput {
            title: "Skills".into(),
            language: JobLanguage::EnUs,
            instructions: "Choose one".into(),
            time_limit_minutes: None,
            questions,
        },
        CreatedBy::User(fixture.actor),
        jiff::Timestamp::now(),
    )
    .await
    .unwrap();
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
    tx.commit().await.unwrap();
    let portal = fixture.portal().await;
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
}

#[tokio::test]
async fn automation_rejects_a_stale_transition_before_issuance() {
    use ats_core::assessments::staff::{AutomationSend, send_automation};
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let request = AutomationSend {
        unit: fixture.unit,
        application: fixture.application,
        run: ats_core::ids::StageAutomationRunId::new(),
        transition: Uuid::new_v4(),
        settings: SendSettings {
            template: fixture.template,
            time_limit_minutes: None,
            passing_score: None,
            advance_to_stage_id: None,
            expires_in_days: None,
        },
    };
    assert!(matches!(
        send_automation(&mut tx, &fixture.queue, request).await,
        Err(StaffError::NotFound)
    ));
    tx.commit().await.unwrap();
    assert!(
        testing::snapshot(&fixture.pool, "assessment_submissions")
            .await
            .is_empty()
    );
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
    // The legacy producer still has a live task. This layout has no such task.
    assert_eq!(delivery.recover(fixture.org, &queue).await.unwrap(), 1);
    assert_eq!(delivery.recover(fixture.org, &queue).await.unwrap(), 0);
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
    let candidate = testing::insert_candidate(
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
        candidate,
        fixture.actor,
        at,
    )
    .await;
    let mut tx = fixture.transaction().await;
    testing::execute_plain(&mut tx, &format!(
        "UPDATE jobs SET location_country_code = 'BR' WHERE organization_id = '{}' AND id = '{}'",
        fixture.org, app.job_id
    )).await;
    let other = fixture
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
    tx.commit().await.unwrap();
    let before = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    let erasure = Erasure::new(fixture.pool.clone(), testing::digest_keys());
    erasure.prepare().await.unwrap();
    let mut tx = fixture.transaction().await;
    let receipt = erasure
        .erase(
            &mut tx,
            &CandidateRef {
                business_unit_id: fixture.unit,
                candidate_id: fixture.candidate,
                at,
            },
            Requester::Staff(fixture.actor),
            None,
        )
        .await
        .unwrap();
    assert_eq!(receipt.status, ErasureStatus::Completed);
    tx.commit().await.unwrap();
    let after = testing::snapshot(&fixture.pool, "assessment_submissions").await;
    assert_eq!(
        before
            .iter()
            .find(|entry| entry.contains(&other.to_string())),
        after
            .iter()
            .find(|entry| entry.contains(&other.to_string()))
    );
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
        calls: std::sync::Mutex<Vec<OutboundEmail>>,
    }
    impl EmailSender for Provider {
        fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
            Box::pin(async move {
                let mut calls = self.calls.lock().unwrap();
                for previous in calls.iter().filter(|sent| {
                    sent.idempotency_key().as_str() == email.idempotency_key().as_str()
                }) {
                    assert_eq!(previous.text_body(), email.text_body());
                    assert_eq!(previous.message_id(), email.message_id());
                }
                let message_id = email.message_id().unwrap().to_owned();
                calls.push(email);
                if calls.len() == 1 {
                    return Err(EmailError::Unavailable);
                }
                Ok(SentEmail { message_id })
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
    assert_eq!(sender.calls.lock().unwrap().len(), 1);
    assert_eq!(delivery.deliver(job).await.unwrap(), Outcome::Stale);
    let mut tx = fixture.transaction().await;
    fixture.staff().resend(&mut tx, id, None).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        changed
            .deliver(ats_core::queue::AssessmentInvitation {
                link_version: 2,
                ..job
            })
            .await
            .unwrap(),
        Outcome::Sent
    );
    let calls = sender.calls.lock().unwrap();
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
        from: Mailbox::new("sender@example.test").unwrap(),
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

#[tokio::test]
async fn invitation_completion_cannot_overwrite_a_correction_during_provider_io() {
    use ats_core::assessments::delivery::{Delivery, Outcome, Route};
    use ats_core::email::{BoxFuture, EmailError, EmailSender, OutboundEmail, SentEmail};
    use std::sync::Arc;
    use tokio::sync::Barrier;
    struct Provider {
        accepted: Barrier,
        release: Barrier,
    }
    impl EmailSender for Provider {
        fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
            Box::pin(async move {
                self.accepted.wait().await;
                self.release.wait().await;
                Ok(SentEmail {
                    message_id: email.message_id().unwrap().to_owned(),
                })
            })
        }
    }
    let fixture = Fixture::new().await;
    let mut tx = fixture.transaction().await;
    let id = fixture.send(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let sender = Arc::new(Provider {
        accepted: Barrier::new(2),
        release: Barrier::new(2),
    });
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
        testing::execute_plain(
            &mut tx,
            &format!(
                "UPDATE portal_sessions SET {expiry}
             WHERE organization_id = '{}' AND candidate_id = '{}'",
                fixture.org, fixture.candidate
            ),
        )
        .await;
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
