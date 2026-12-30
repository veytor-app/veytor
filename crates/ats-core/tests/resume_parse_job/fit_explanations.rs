//! `fit_explanations`: read and store, and what the consent purge, the export and the erasure do
//! to them (resume matching spec §§5.7, 7.9, 7.11).

use ats_core::fit::{
    ExplanationDimension, ExplanationEvidence, ExplanationItem, ExplanationOutcome,
    ExplanationPolarity, ExplanationStatus, NewExplanation, StoreResult, current_explanation,
    store_explanation,
};

use super::*;

const MARKER: &str = "Zyxwvu statement";

fn items() -> Vec<ExplanationItem> {
    vec![ExplanationItem {
        criterion_id: Uuid::nil(),
        dimension: ExplanationDimension::SkillRelevance,
        polarity: ExplanationPolarity::Missing,
        statement: MARKER.to_owned(),
        evidence: ExplanationEvidence::None,
        citation: None,
    }]
}

/// A candidate with one parsed resume and the grant it was parsed under.
async fn parsed(sender: Option<&str>) -> (Fixture, Uuid) {
    let f = fixture().await;
    let document = f.document(RESUME, sender).await;
    f.consent(ConsentAction::Granted).await;
    let input = f.eligible(document).await[0];
    f.jobs.parse(input).await.expect("the job");
    (f, input.parse_id)
}

impl Fixture {
    /// The `ai_scoring` grant active now.
    async fn grant(&self) -> Uuid {
        self.sql(&format!(
            "SELECT id FROM privacy_consents
             WHERE talvoro_consent_active(organization_id, business_unit_id, candidate_id,
                       'ai_scoring', id, '{}'::timestamptz)",
            self.now
        ))
        .await
    }

    /// A new application of the candidate, to a job of its own.
    async fn application(&self) -> Uuid {
        let owner: Uuid = self.sql("SELECT id FROM users LIMIT 1").await;
        let owner = UserId::from_uuid(owner);
        insert_application(
            &self.pool,
            self.org,
            self.unit,
            self.candidate,
            owner,
            self.now,
        )
        .await
        .application_id
    }

    async fn store_succeeded(&self, application: Uuid, parse: Uuid, hash: [u8; 32]) {
        let items = items();
        let new = NewExplanation {
            application_id: application,
            input_hash: hash,
            resume_parse_id: parse,
            outcome: ExplanationOutcome::Succeeded {
                items: &items,
                downgraded_count: 2,
                consent_grant_id: self.grant().await,
                ai_audit_entry_id: Uuid::new_v4(),
            },
        };
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let stored = store_explanation(&mut tx, self.unit, &new, self.now)
            .await
            .unwrap();
        assert_eq!(stored, StoreResult::Stored);
        tx.commit().await.unwrap();
    }

    /// The candidate's export, as staff ask for it.
    async fn export(&self) -> serde_json::Value {
        let f = self;
        let owner: Uuid = f.sql("SELECT id FROM users LIMIT 1").await;
        let user = UserId::from_uuid(owner);
        let token = testing::insert_session(&f.pool, f.org, user, f.now).await;
        let staff = sessions::resolve(&f.pool, &token, f.now)
            .await
            .unwrap()
            .unwrap()
            .1
            .unwrap();
        let mut tx = testing::tenant_tx(&f.pool, f.org).await;
        let exported = testing::export_document(
            &mut tx,
            &f.reference(),
            &export::Caller {
                audience: &ExportAudience::Staff(staff.clone()),
                actor: Actor::User(user),
                trace_id: None,
            },
            export::ExportFor::NewRequest,
            &registry::ExportContext {
                screening_hash_key: None,
                white_label_rpo: false,
                keys: &testing::digest_keys(),
                store: Some(f.store.as_ref()),
                clock: f.jobs.clock.as_ref(),
                share_grant: None,
            },
        )
        .await
        .expect("export");
        tx.commit().await.unwrap();
        exported
    }

    /// A score of the application's resume under the active grant.
    async fn evaluate(&self, application: Uuid, parse: Uuid) {
        let grant = self.grant().await;
        let digest = "a".repeat(64);
        let _: Uuid = self
            .sql(&format!(
                "INSERT INTO application_fit_evaluations (id, organization_id, business_unit_id,
                     application_id, application_created_at, candidate_id, job_id,
                     resume_parse_id, settings, settings_version, criteria_digest,
                     consent_grant_id, config_digest, overall_skill_sim, recent_skill_sim,
                     fit_raw, score_halves, score_100, tier, criteria_details, ai_audit_entry_id,
                     revision, evaluated_at)
                 SELECT gen_random_uuid(), organization_id, business_unit_id, id, created_at,
                     candidate_id, job_id, '{parse}', '{{}}', 1, decode('{digest}', 'hex'),
                     '{grant}', '{digest}', 500, 500, 500, 5, 50, 'medium', '[]',
                     gen_random_uuid(), 1, created_at
                 FROM applications WHERE id = '{application}'
                 RETURNING id"
            ))
            .await;
    }

    async fn store(
        &self,
        application: Uuid,
        parse: Uuid,
        hash: [u8; 32],
        outcome: ExplanationOutcome<'_>,
    ) -> StoreResult {
        let new = NewExplanation {
            application_id: application,
            input_hash: hash,
            resume_parse_id: parse,
            outcome,
        };
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let stored = store_explanation(&mut tx, self.unit, &new, self.now)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        stored
    }

    async fn explanation(
        &self,
        application: Uuid,
        hash: [u8; 32],
    ) -> Option<ats_core::fit::StoredExplanation> {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        current_explanation(&mut tx, self.unit, application, &hash, self.now)
            .await
            .unwrap()
    }

    async fn explained(&self) -> Vec<Uuid> {
        self.sql("SELECT coalesce(array_agg(application_id), '{}') FROM fit_explanations")
            .await
    }
}

#[tokio::test]
async fn an_explanation_is_read_by_its_hash_under_the_active_grant_only() {
    let (f, parse) = parsed(None).await;
    let application = f.application().await;
    let stored = f
        .store(application, parse, [1; 32], ExplanationOutcome::Pending)
        .await;
    assert_eq!(stored, StoreResult::Stored);
    let stored = f.explanation(application, [1; 32]).await.expect("pending");
    assert_eq!(stored.status, ExplanationStatus::Pending);
    assert_eq!(stored.completed_at, None);

    // The outcome replaces the pending row of its hash.
    f.store_succeeded(application, parse, [1; 32]).await;
    let stored = f.explanation(application, [1; 32]).await.expect("stored");
    assert_eq!(stored.status, ExplanationStatus::Succeeded);
    assert_eq!(stored.items, items());
    assert_eq!(stored.downgraded_count, 2);
    assert_eq!(stored.completed_at, Some(f.now));
    assert!(f.explanation(application, [2; 32]).await.is_none());

    // A new hash deletes the application's other explanation.
    f.store_succeeded(application, parse, [2; 32]).await;
    assert!(f.explanation(application, [1; 32]).await.is_none());
    assert_eq!(f.explained().await, vec![application]);

    f.consent(ConsentAction::Withdrawn).await;
    assert!(f.explanation(application, [2; 32]).await.is_none());
}

#[tokio::test]
async fn the_purge_keeps_the_explanations_of_the_active_grant_only() {
    let (f, parse) = parsed(None).await;
    let (old, new) = (f.application().await, f.application().await);
    f.store_succeeded(old, parse, [1; 32]).await;
    f.consent(ConsentAction::Withdrawn).await;
    f.consent(ConsentAction::Granted).await;
    f.store_succeeded(new, parse, [1; 32]).await;
    // The row of a running job holds no content and no grant.
    let running = f.application().await;
    f.store(running, parse, [1; 32], ExplanationOutcome::Pending)
        .await;

    f.jobs.purge(f.purge_input()).await.expect("the purge");
    let kept = f.explained().await;
    assert_eq!(kept.len(), 2, "{kept:?}");
    assert!(kept.contains(&new) && kept.contains(&running), "{kept:?}");

    f.consent(ConsentAction::Withdrawn).await;
    f.jobs.purge(f.purge_input()).await.expect("the purge");
    assert_eq!(f.explained().await, vec![running]);
}

#[tokio::test]
async fn the_export_holds_an_explanation_only_under_its_grant_and_address() {
    let (f, parse) = parsed(Some("ana@acme.test")).await;
    let application = f.application().await;
    f.store_succeeded(application, parse, [1; 32]).await;

    let export = async || f.export().await;
    let held = export().await;
    assert!(
        held["fit_explanations"].to_string().contains(MARKER),
        "{held}"
    );

    f.change_email("new@acme.test").await;
    let corrected = export().await;
    assert!(!corrected.to_string().contains(MARKER), "{corrected}");
    let withheld = serde_json::json!({
        "section": "application_fit_evaluations",
        "count": 1,
        "reason": "confirmed_under_previous_address",
    });
    assert!(
        corrected["omitted"].as_array().unwrap().contains(&withheld),
        "{corrected}"
    );

    f.change_email("ana@acme.test").await;
    f.consent(ConsentAction::Withdrawn).await;
    let withdrawn = export().await;
    assert!(!withdrawn.to_string().contains(MARKER), "{withdrawn}");
}

#[tokio::test]
async fn a_withheld_score_and_explanation_of_one_application_count_once() {
    let (f, parse) = parsed(Some("ana@acme.test")).await;
    let application = f.application().await;
    f.store_succeeded(application, parse, [1; 32]).await;
    f.evaluate(application, parse).await;
    let held = f.export().await;
    for section in ["application_fit_evaluations", "fit_explanations"] {
        assert_eq!(held[section].as_array().unwrap().len(), 1, "{held}");
    }

    f.change_email("new@acme.test").await;
    let corrected = f.export().await;

    let omitted: Vec<_> = corrected["omitted"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["section"] == "application_fit_evaluations")
        .collect();
    assert_eq!(
        omitted,
        [&serde_json::json!({
            "section": "application_fit_evaluations",
            "count": 1,
            "reason": "confirmed_under_previous_address",
        })]
    );
}

#[tokio::test]
async fn erasure_deletes_every_explanation() {
    let (f, parse) = parsed(None).await;
    let application = f.application().await;
    f.store_succeeded(application, parse, [1; 32]).await;
    f.consent(ConsentAction::Withdrawn).await;
    f.consent(ConsentAction::Granted).await;
    let second = f.application().await;
    f.store_succeeded(second, parse, [1; 32]).await;

    let owner: Uuid = f.sql("SELECT id FROM users LIMIT 1").await;
    let mut tx = testing::tenant_tx(&f.pool, f.org).await;
    // Past every legal hold an application can set, so the erasure runs now.
    let later = CandidateRef {
        at: f.now + jiff::SignedDuration::from_hours(24 * 3650),
        ..f.reference()
    };
    let receipt = Erasure::new(f.pool.clone(), testing::digest_keys())
        .erase(
            &mut tx,
            &later,
            Requester::Staff(UserId::from_uuid(owner)),
            None,
        )
        .await
        .expect("erase");
    tx.commit().await.unwrap();
    assert!(receipt.erased_at.is_some(), "{receipt:?}");
    assert!(f.explained().await.is_empty());
}

#[test]
fn another_organization_reads_and_writes_no_explanation() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (f, parse, application, other) = runtime.block_on(async {
        let (f, parse) = parsed(None).await;
        let application = f.application().await;
        f.store_succeeded(application, parse, [7; 32]).await;
        let other = testing::create_organization(&f.pool, "other").await.0;
        (f, parse, application, other)
    });
    let snapshot = "SELECT jsonb_agg(to_jsonb(e))::text FROM fit_explanations e";
    let before: String = runtime.block_on(f.sql(snapshot));
    let hashes = proptest::prop_oneof![
        proptest::strategy::Just([7_u8; 32]),
        proptest::array::uniform32(0..=u8::MAX),
    ];
    TestRunner::new(Config::with_cases(32))
        .run(&hashes, |hash| {
            runtime.block_on(async {
                let mut tx = testing::tenant_tx(&f.pool, other).await;
                let read = current_explanation(&mut tx, f.unit, application, &hash, f.now)
                    .await
                    .unwrap();
                assert!(read.is_none());
                let new = NewExplanation {
                    application_id: application,
                    input_hash: hash,
                    resume_parse_id: parse,
                    outcome: ExplanationOutcome::Pending,
                };
                let stored = store_explanation(&mut tx, f.unit, &new, f.now)
                    .await
                    .unwrap();
                assert_eq!(stored, StoreResult::NoSuchApplication);
                tx.commit().await.unwrap();
            });
            Ok(())
        })
        .unwrap();
    assert_eq!(runtime.block_on(f.sql::<String>(snapshot)), before);
}

#[tokio::test]
async fn a_pending_or_failed_run_keeps_the_explanation_of_an_active_grant() {
    let (f, parse) = parsed(None).await;
    let application = f.application().await;
    let failed = || ExplanationOutcome::Failed {
        failure_code: "provider_failed",
    };
    f.store_succeeded(application, parse, [1; 32]).await;
    let succeeded = f.explanation(application, [1; 32]).await;

    for outcome in [ExplanationOutcome::Pending, failed()] {
        let stored = f.store(application, parse, [1; 32], outcome).await;
        assert_eq!(stored, StoreResult::Kept);
        assert_eq!(f.explanation(application, [1; 32]).await, succeeded);
    }

    // The explanation of a grant no longer active is replaced.
    f.consent(ConsentAction::Withdrawn).await;
    f.consent(ConsentAction::Granted).await;
    for (outcome, status) in [
        (ExplanationOutcome::Pending, ExplanationStatus::Pending),
        (failed(), ExplanationStatus::Failed),
    ] {
        let stored = f.store(application, parse, [1; 32], outcome).await;
        assert_eq!(stored, StoreResult::Stored);
        let current = f.explanation(application, [1; 32]).await.expect("stored");
        assert_eq!(current.status, status);
        assert!(current.items.is_empty());
    }

    // A success replaces a failure.
    f.store_succeeded(application, parse, [1; 32]).await;
    let current = f.explanation(application, [1; 32]).await.expect("stored");
    assert_eq!(current.status, ExplanationStatus::Succeeded);
}

#[tokio::test]
async fn another_business_unit_reads_and_writes_no_explanation() {
    let (f, parse) = parsed(None).await;
    let application = f.application().await;
    f.store_succeeded(application, parse, [7; 32]).await;
    let other = testing::create_business_unit(&f.pool, f.org, "Other unit").await;
    let snapshot = "SELECT jsonb_agg(to_jsonb(e))::text FROM fit_explanations e";
    let before: String = f.sql(snapshot).await;

    let mut tx = testing::tenant_tx(&f.pool, f.org).await;
    let read = current_explanation(&mut tx, other, application, &[7; 32], f.now)
        .await
        .unwrap();
    assert!(read.is_none());
    // Another hash would delete the application's explanation in its own unit.
    let new = NewExplanation {
        application_id: application,
        input_hash: [8; 32],
        resume_parse_id: parse,
        outcome: ExplanationOutcome::Pending,
    };
    let stored = store_explanation(&mut tx, other, &new, f.now)
        .await
        .unwrap();
    assert_eq!(stored, StoreResult::NoSuchApplication);
    tx.commit().await.unwrap();

    assert_eq!(f.sql::<String>(snapshot).await, before);
}

#[tokio::test]
async fn recovery_purges_an_explanation_whose_purge_used_up_its_attempts() {
    for end in [ConsentAction::Withdrawn, ConsentAction::Expired] {
        let (f, parse) = parsed(None).await;
        let application = f.application().await;
        f.store_succeeded(application, parse, [1; 32]).await;
        f.recover(100).await;
        assert!(f.queue.take_purges().is_empty(), "the grant is active");

        // Only the explanation is left of the grant.
        f.sql::<i64>(
            "WITH c AS (UPDATE resume_parses SET status = 'awaiting_consent',
                 source_text = NULL, source_text_sha256 = NULL, parsed_profile_json = NULL,
                 consent_grant_id = NULL, completed_at = NULL RETURNING 1)
             SELECT count(*) FROM c",
        )
        .await;
        f.consent(end).await;

        f.recover(100).await;
        let purges = f.queue.take_purges();
        assert_eq!(purges, [f.purge_input()], "{end:?}");
        f.jobs.purge(purges[0]).await.expect("the purge");
        let kept: i64 = f.sql("SELECT count(*) FROM fit_explanations").await;
        assert_eq!(kept, 0, "{end:?}");
    }
}

#[tokio::test]
async fn an_explanation_without_a_grant_queues_no_purge() {
    let (f, parse) = parsed(None).await;
    let application = f.application().await;
    let failed = ExplanationOutcome::Failed {
        failure_code: "provider_error",
    };
    assert_eq!(
        f.store(application, parse, [1; 32], ExplanationOutcome::Pending)
            .await,
        StoreResult::Stored
    );
    assert_eq!(
        f.store(f.application().await, parse, [2; 32], failed).await,
        StoreResult::Stored
    );
    f.sql::<i64>(
        "WITH c AS (UPDATE resume_parses SET status = 'awaiting_consent', source_text = NULL,
             source_text_sha256 = NULL, parsed_profile_json = NULL, consent_grant_id = NULL,
             completed_at = NULL RETURNING 1)
         SELECT count(*) FROM c",
    )
    .await;
    f.consent(ConsentAction::Withdrawn).await;
    for _ in 0..2 {
        f.recover(100).await;
        assert!(f.queue.take_purges().is_empty());
    }
    let kept: i64 = f.sql("SELECT count(*) FROM fit_explanations").await;
    assert_eq!(kept, 2);
}
