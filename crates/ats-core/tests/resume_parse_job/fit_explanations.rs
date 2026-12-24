//! `fit_explanations`: read and store, and what the consent purge, the export and the erasure do
//! to them (resume matching spec §§5.7, 7.9, 7.11).

use ats_core::fit::{
    ExplanationDimension, ExplanationEvidence, ExplanationItem, ExplanationOutcome,
    ExplanationPolarity, ExplanationStatus, NewExplanation, current_explanation, store_explanation,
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
        assert!(store_explanation(&mut tx, &new, self.now).await.unwrap());
        tx.commit().await.unwrap();
    }

    async fn explanation(
        &self,
        application: Uuid,
        hash: [u8; 32],
    ) -> Option<ats_core::fit::StoredExplanation> {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        current_explanation(&mut tx, application, &hash, self.now)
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
    let pending = NewExplanation {
        application_id: application,
        input_hash: [1; 32],
        resume_parse_id: parse,
        outcome: ExplanationOutcome::Pending,
    };
    let mut tx = testing::tenant_tx(&f.pool, f.org).await;
    assert!(store_explanation(&mut tx, &pending, f.now).await.unwrap());
    tx.commit().await.unwrap();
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

    f.jobs.purge(f.purge_input()).await.expect("the purge");
    assert_eq!(f.explained().await, vec![new]);

    f.consent(ConsentAction::Withdrawn).await;
    f.jobs.purge(f.purge_input()).await.expect("the purge");
    assert!(f.explained().await.is_empty());
}

#[tokio::test]
async fn the_export_holds_an_explanation_only_under_its_grant_and_address() {
    let (f, parse) = parsed(Some("ana@acme.test")).await;
    let application = f.application().await;
    f.store_succeeded(application, parse, [1; 32]).await;

    let owner: Uuid = f.sql("SELECT id FROM users LIMIT 1").await;
    let user = UserId::from_uuid(owner);
    let token = testing::insert_session(&f.pool, f.org, user, f.now).await;
    let staff = sessions::resolve(&f.pool, &token, f.now)
        .await
        .unwrap()
        .unwrap()
        .1
        .unwrap();
    let export = async || {
        let mut tx = testing::tenant_tx(&f.pool, f.org).await;
        let exported = registry::export(
            &mut tx,
            &f.reference(),
            &ExportAudience::Staff(staff.clone()),
            RequestedBy::Staff,
            Actor::User(user),
            registry::ExportFor::NewRequest,
            None,
            &registry::ExportContext {
                keys: &testing::digest_keys(),
                store: Some(f.store.as_ref()),
                clock: f.jobs.clock.as_ref(),
            },
        )
        .await
        .expect("export");
        tx.commit().await.unwrap();
        exported
    };
    let held = export().await;
    assert!(
        held["fit_explanations"].to_string().contains(MARKER),
        "{held}"
    );

    f.change_email("new@acme.test").await;
    let corrected = export().await;
    assert!(!corrected.to_string().contains(MARKER), "{corrected}");
    let withheld = serde_json::json!({
        "section": "fit_explanations",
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
                let read = current_explanation(&mut tx, application, &hash, f.now)
                    .await
                    .unwrap();
                assert!(read.is_none());
                let new = NewExplanation {
                    application_id: application,
                    input_hash: hash,
                    resume_parse_id: parse,
                    outcome: ExplanationOutcome::Pending,
                };
                assert!(!store_explanation(&mut tx, &new, f.now).await.unwrap());
                tx.commit().await.unwrap();
            });
            Ok(())
        })
        .unwrap();
    assert_eq!(runtime.block_on(f.sql::<String>(snapshot)), before);
}
