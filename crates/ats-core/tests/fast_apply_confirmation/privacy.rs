//! The candidate data provider: what a confirmed candidate's export lists and what their erasure
//! removes (§§5.5, 5.7).

use ats_core::candidates::identity::ProofKind;
use ats_core::ids::CandidateId;
use ats_core::portal::PortalAccess;
use ats_core::privacy::audit::Actor;
use ats_core::privacy::erasure::{Erasure, ErasureStatus, Requester, UNCONFIRMED_PHONE_NOTICE};
use ats_core::privacy::export::{Caller, ExportError, ExportFor};
use ats_core::privacy::registry::{CandidateRef, ExportContext};
use ats_core::privacy::{ExportAudience, registry::PROVIDERS};
use ats_core::secret::Secret;
use ats_core::storage::{ContentKind, LocalFsObjectStore, ObjectKey, ObjectStore};
use serde_json::{Value, json};

use ats_core::country_packs::privacy::PrivacyProfile;
use ats_core::country_packs::{CountryCode, CountryPackRegistry};

use super::*;
use ats_core::country_packs::Purpose;
use ats_core::privacy::consents::ConsentAction;

/// A confirmed candidate of [`EMAIL`] with one submission and its resume.
async fn confirmed(fixture: &Fixture) -> CandidateId {
    let submission = fixture.submit("New Person", 'a').await;
    let proof = fixture.session(submission).await;
    fixture.confirm(&proof, submission).await.unwrap();
    CandidateId::from_uuid(
        fixture
            .scalar(
                "SELECT candidate_id FROM application_submissions WHERE candidate_id IS NOT NULL",
            )
            .await,
    )
}

impl Fixture {
    async fn execute(&self, sql: &str) {
        testing::system_execute(&self.pool, sql).await;
    }

    fn reference(&self, candidate: CandidateId, at: Timestamp) -> CandidateRef {
        CandidateRef {
            business_unit_id: self.unit,
            candidate_id: candidate,
            at,
        }
    }

    /// The candidate's own export, `waited` after the session was authenticated.
    pub(super) async fn export(
        &self,
        candidate: CandidateId,
        waited: Duration,
    ) -> Result<Value, ExportError> {
        let (_, token) = testing::insert_portal_session(
            &self.pool,
            self.org,
            self.unit,
            candidate,
            "export@example.test",
            self.clock_now(),
        )
        .await;
        let principal =
            ats_core::portal::sessions::authenticate(&self.pool, &self.keys, &token, &self.clock)
                .await
                .unwrap()
                .unwrap();
        let mut tx = principal
            .begin(&self.pool, PortalAccess::Write, &self.clock)
            .await
            .unwrap()
            .unwrap();
        self.clock.advance(waited);
        let root = std::env::temp_dir();
        let store = LocalFsObjectStore::new(
            root,
            Secret::new(vec![7; 32]),
            1024,
            Arc::new(ManualClock::new(self.clock_now())),
        );
        let stored: String = self
            .scalar("SELECT object_key FROM candidate_documents")
            .await;
        let name = stored.rsplit('/').next().unwrap();
        let key = ObjectKey::for_organization(self.org.as_uuid(), "resumes", name).unwrap();
        // A second export in one test finds the object already stored.
        let _ = store
            .put(
                &key,
                &testing::erasure::pdf_with("resume"),
                ContentKind::Pdf,
            )
            .await;
        let audience = ExportAudience::Candidate(principal);
        let result = testing::export_document(
            &mut tx,
            &self.reference(candidate, self.clock_now()),
            &Caller {
                audience: &audience,
                actor: Actor::Candidate(candidate),
                trace_id: None,
            },
            ExportFor::NewRequest,
            &ExportContext {
                screening_hash_key: None,
                keys: &self.keys,
                store: Some(&store),
                clock: &self.clock,
                white_label_rpo: false,
                share_grant: None,
            },
        )
        .await;
        if result.is_ok() {
            tx.commit().await.unwrap();
        }
        result
    }

    pub(super) async fn erase(&self, candidate: CandidateId) {
        // Past any legal hold.
        let at = "2040-01-01T00:00:00Z".parse().unwrap();
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let receipt = Erasure::new(self.pool.clone(), self.keys.clone())
            .erase(
                &mut tx,
                &self.reference(candidate, at),
                Requester::Staff(self.actor),
                None,
            )
            .await
            .unwrap();
        assert_eq!(receipt.status, ErasureStatus::Completed);
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn an_export_lists_submissions_and_files_without_digests_or_disqualification() {
    let fixture = fixture().await;
    let candidate = confirmed(&fixture).await;

    let document = fixture.export(candidate, Duration::ZERO).await.unwrap();

    assert_eq!(document["status"], "complete");
    assert_eq!(document["omitted"], json!([]));
    let submission = &document["application_submissions"][0];
    assert_eq!(submission["reference"], "ABCD1234");
    assert_eq!(submission["confirmed_via"], "email_link");
    assert_eq!(submission["submitted_contact"]["email"], EMAIL);
    let file = &document["files"][0];
    assert_eq!(file["kind"], "resume");
    assert!(file["url"].as_str().unwrap().contains("/v1/files/"));
    assert!(file["submission_confirmed_at"].is_string());
    assert!(file.get("object_key").is_none());
    let text = document.to_string();
    for hidden in ["digest", "disqualifying", "knockout", "object_key"] {
        assert!(!text.contains(hidden), "{hidden}");
    }
    let completeness: String = fixture
        .scalar("SELECT completeness FROM privacy_requests WHERE kind = 'export'")
        .await;
    assert_eq!(completeness, "complete");
}

#[tokio::test]
async fn an_export_lists_the_purposes_the_confirmation_granted() {
    let fixture = fixture().await;
    // Ticked, and so stored, in the reverse order of `Purpose::ALL`.
    let ticked = vec![
        ticked(&fixture, Purpose::TalentPool).await,
        ticked(&fixture, Purpose::AiScoring).await,
    ];
    let submission = fixture
        .submit_with(EMAIL, "New Person", 'a', &[], ticked)
        .await;
    let proof = fixture.session(submission).await;
    fixture.confirm(&proof, submission).await.unwrap();
    let candidate = CandidateId::from_uuid(
        fixture
            .scalar("SELECT candidate_id FROM application_submissions")
            .await,
    );

    // Without the indexes on `purpose` the rows come in the order they were stored.
    for drop in [
        "ALTER TABLE privacy_consents
         DROP CONSTRAINT privacy_consents_organization_id_candidate_id_purpose_occur_key",
        "ALTER TABLE privacy_consents
         DROP CONSTRAINT privacy_consents_organization_id_candidate_id_purpose_id_key CASCADE",
    ] {
        fixture.run(drop).await;
    }

    let document = fixture.export(candidate, Duration::ZERO).await.unwrap();

    assert_eq!(
        document["application_submissions"][0]["purposes"],
        json!(["ai_scoring", "talent_pool"])
    );
}

#[tokio::test]
async fn a_submission_confirmed_under_a_previous_address_is_left_out_and_said_so() {
    let fixture = fixture().await;
    let candidate = confirmed(&fixture).await;
    fixture
        .run(&format!(
            "UPDATE candidates SET email = 'changed@example.test' WHERE id = '{}'",
            candidate.as_uuid()
        ))
        .await;

    let document = fixture.export(candidate, Duration::ZERO).await.unwrap();

    assert_eq!(document["application_submissions"], json!([]));
    assert_eq!(document["files"], json!([]));
    assert_eq!(document["status"], "partial");
    assert_eq!(
        document["omitted"],
        json!([{
            "section": "resume_parses",
            "count": 1,
            "reason": "confirmed_under_previous_address",
        }, {
            "section": "application_submissions",
            "count": 1,
            "reason": "confirmed_under_previous_address",
        }])
    );
    let completeness: String = fixture
        .scalar("SELECT completeness FROM privacy_requests WHERE kind = 'export'")
        .await;
    assert_eq!(completeness, "partial");
}

#[tokio::test]
async fn a_session_that_expires_before_the_export_holds_the_candidate_exports_nothing() {
    let fixture = fixture().await;
    let candidate = confirmed(&fixture).await;

    let result = fixture
        .export(candidate, Duration::from_secs(48 * 3600))
        .await;

    assert!(matches!(result, Err(ExportError::SessionEnded)));
    assert_eq!(fixture.count("privacy_requests").await, 0);
}

#[tokio::test]
async fn an_erasure_removes_the_candidates_records_and_the_unconfirmed_ones_under_their_email() {
    let fixture = fixture().await;
    let candidate = confirmed(&fixture).await;
    let waiting = fixture.submit("New Person", 'b').await;
    fixture.session(waiting).await;
    let other = fixture
        .submit_with("other@example.test", "Other Person", 'c', &[], Vec::new())
        .await;
    let phone = fixture
        .store_submission(
            Key::Phone("+5511999990000", LinkToken::generate()),
            "Phone Person",
            'd',
            &[],
            Vec::new(),
        )
        .await
        .0;

    fixture.erase(candidate).await;

    let left: Vec<Uuid> = vec![other.as_uuid(), phone.as_uuid()];
    let stayed: i64 = fixture
        .scalar(&format!(
            "SELECT count(*) FROM application_submissions WHERE id IN ('{}', '{}')",
            left[0], left[1]
        ))
        .await;
    assert_eq!(stayed, 2);
    assert_eq!(fixture.count("application_submissions").await, 2);
    assert_eq!(fixture.count("candidate_documents").await, 0);
    assert_eq!(fixture.count("application_confirmation_sessions").await, 0);
    // The confirmed resume and the unconfirmed one.
    assert_eq!(fixture.count("object_deletions").await, 2);
    let response: String = fixture
        .scalar("SELECT response FROM privacy_requests WHERE kind = 'erasure'")
        .await;
    assert_eq!(response, UNCONFIRMED_PHONE_NOTICE);
}

#[test]
fn one_provider_claims_both_tables() {
    let claimants = PROVIDERS
        .iter()
        .filter(|provider| provider.tables().contains(&"application_submissions"))
        .count();
    assert_eq!(claimants, 1);
}

#[tokio::test]
async fn an_export_gives_a_profile_only_under_the_grant_active_now() {
    let fixture = fixture().await;
    let candidate = confirmed(&fixture).await;
    let grant = |action| {
        testing::ai_feature::append_consent(
            &fixture.pool,
            fixture.org,
            fixture.unit,
            candidate,
            Purpose::AiScoring,
            action,
            1,
            None,
            fixture.clock_now(),
        )
    };
    let first = grant(ConsentAction::Granted).await;
    fixture
        .run(&format!(
            "UPDATE resume_parses SET status = 'succeeded', source_text = 'text',
                 source_text_sha256 = sha256('text'), consent_grant_id = '{}',
                 parsed_profile_json = '{{\"version\": 1}}'",
            first.id.as_uuid()
        ))
        .await;

    let document = fixture.export(candidate, Duration::ZERO).await.unwrap();
    assert_eq!(document["resume_parses"][0]["profile"]["version"], 1);

    // Withdrawn and granted again, before any purge ran.
    grant(ConsentAction::Withdrawn).await;
    grant(ConsentAction::Granted).await;
    let document = fixture.export(candidate, Duration::ZERO).await.unwrap();
    assert_eq!(document["resume_parses"][0]["status"], "succeeded");
    assert_eq!(document["resume_parses"][0]["profile"], Value::Null);
}

/// Each document row is exported or withheld by its own address proof, never by its object: a
/// mailed-in row and a phone-confirmed row on one object (resume matching spec §4).
#[tokio::test]
async fn two_rows_on_one_object_are_each_decided_by_their_own_address() {
    const PHONE: &str = "+5511999990000";
    let fixture = fixture().await;
    let candidate = confirmed(&fixture).await;
    let digest = |kind, value| {
        fixture
            .keys
            .proof_key_digest(fixture.org, kind, value)
            .to_array()
    };
    let phone_digest = hex::encode(digest(ProofKind::Phone, PHONE));
    let email_digest = hex::encode(digest(ProofKind::Email, EMAIL));
    fixture
        .execute(&format!(
            "UPDATE application_submissions SET contact_key_kind = 'phone',
                 confirmation_token_sha256 = repeat('a', 64),
                 confirmed_via = 'phone_code',
                 contact_key_digest = decode('{phone_digest}', 'hex')"
        ))
        .await;
    fixture
        .execute(&format!(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, kind, object_key, content_kind, size_bytes, sha256, file_name,
                 channel, review_status, created_at, sender_key_digest)
             SELECT gen_random_uuid(), organization_id, business_unit_id, candidate_id, kind,
                 object_key, content_kind, size_bytes + 1, sha256, 'mailed.pdf',
                 'inbound_email', 'accepted', created_at, decode('{email_digest}', 'hex')
             FROM candidate_documents"
        ))
        .await;

    for (email, phone, listed, withheld) in [
        (EMAIL, PHONE, 2, 0),
        ("moved@example.test", PHONE, 1, 1),
        ("moved@example.test", "+5511999991111", 0, 1),
        (EMAIL, PHONE, 2, 0),
    ] {
        fixture
            .execute(&format!(
                "UPDATE candidates SET email = '{email}', phone = '{phone}',
                     phone_digest = decode(repeat('ab', 32), 'hex')
                 WHERE id = '{}'",
                candidate.as_uuid()
            ))
            .await;
        let document = fixture.export(candidate, Duration::ZERO).await.unwrap();
        let files = document["files"].as_array().unwrap();
        assert_eq!(files.len(), listed, "{email} {phone}: {document}");
        let counted = document["omitted"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["section"] == "candidate_documents")
            .map_or(0, |entry| entry["count"].as_u64().unwrap());
        assert_eq!(counted, withheld, "{email} {phone}: {document}");
    }
}

#[tokio::test]
async fn a_current_unit_notice_is_granted_to_a_candidate_who_lives_under_another_pack() {
    let fixture = fixture().await;
    let consent = ticked(&fixture, Purpose::TalentPool).await;
    let submission = fixture
        .submit_with(EMAIL, "New Person", 'a', &[], vec![consent])
        .await;
    fixture
        .run(
            "UPDATE application_submissions
             SET submitted_contact = jsonb_set(submitted_contact, '{country_code}', '\"BR\"')",
        )
        .await;
    let proof = fixture.session(submission).await;
    fixture.confirm(&proof, submission).await.unwrap();

    let country: String = fixture
        .scalar("SELECT country_code FROM candidates WHERE email = 'new@example.test'")
        .await;
    assert_eq!(country, "BR");
    let unit_country: String = fixture
        .scalar("SELECT country_code FROM business_units LIMIT 1")
        .await;
    assert_ne!(unit_country, "BR");
    assert_eq!(fixture.count("privacy_consents").await, 1);
}

/// Every pack holds 24 months today, so Brazil's is shortened here.
fn shorter_in_brazil(country: CountryCode) -> PrivacyProfile {
    let mut profile = CountryPackRegistry::privacy_profile(country);
    if country.as_str() == "BR" {
        profile.talent_pool_validity_months = 6;
    }
    profile
}

/// The submission's country is the country of its phone number: for a candidate that exists,
/// the expiry of a grant follows the stored country.
#[tokio::test]
async fn the_stored_country_governs_the_expiry_for_an_existing_candidate() {
    for (stored, phone, expires) in [("US", "BR", "2028-01-01"), ("BR", "US", "2026-07-01")] {
        let fixture = fixture().await;
        fixture
            .run(&format!("UPDATE candidates SET country_code = '{stored}'"))
            .await;
        let consent = ticked(&fixture, Purpose::TalentPool).await;
        let submission = fixture
            .submit_with(
                "existing@example.test",
                "Existing Person",
                'a',
                &[],
                vec![consent],
            )
            .await;
        fixture
            .run(&format!(
                "UPDATE application_submissions SET submitted_contact =
                     jsonb_set(submitted_contact, '{{country_code}}', '\"{phone}\"')"
            ))
            .await;
        let proof = fixture.session(submission).await;
        Confirming {
            privacy_profile: shorter_in_brazil,
            ..fixture.confirming()
        }
        .by_email(&proof, submission)
        .await
        .unwrap();

        assert_eq!(fixture.count("candidates").await, 1);
        let expiry: String = fixture
            .scalar(
                "SELECT to_char(expires_at AT TIME ZONE 'UTC', 'YYYY-MM-DD') FROM privacy_consents",
            )
            .await;
        assert_eq!(expiry, expires, "stored {stored}, phone {phone}");
    }
}
