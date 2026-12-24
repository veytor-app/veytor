//! Confirming a submission by the code sent to its phone (§§7.6, 7.8; ADR 0010 section 5).

use ats_core::fast_apply::codes::{SubmissionContacts, confirmation_token_hash, resend};
use ats_core::fast_apply::confirmation::phone::ByCode;
use ats_core::identity::send::{Delivered, Sender, deliver};
use ats_core::identity::verify::prove;
use ats_core::identity::{CodeMessage, RecordingCodeChannel};

use super::*;

const PHONE: &str = "+14155550100";

impl Fixture {
    /// Stores a phone submission and delivers its code. Returns it with the request token and
    /// the code.
    pub(super) async fn phone_submit(
        &self,
        name: &str,
        file: char,
        pending: Vec<PendingConsent>,
    ) -> (ApplicationSubmissionId, LinkToken, String) {
        let token = LinkToken::generate();
        let (id, outcome) = self
            .store_submission(Key::Phone(PHONE, token.clone()), name, file, &[], pending)
            .await;
        let intake::Outcome::Stored {
            code: Some(challenge),
        } = outcome
        else {
            panic!("no code was requested");
        };
        let code = self.delivered_code(challenge).await;
        (id, token, code)
    }

    pub(super) async fn delivered_code(&self, challenge: Uuid) -> String {
        let channel = RecordingCodeChannel::new();
        let submissions = SubmissionContacts::new(self.pool.clone());
        let sender = Sender {
            keys: &self.keys,
            channel: &channel,
            clock: &self.clock,
            origin: ORIGIN,
            submissions: &submissions,
        };
        assert_eq!(
            deliver(&self.pool, &sender, challenge).await.unwrap(),
            Delivered::Sent
        );
        match &channel.sent().last().unwrap().message {
            CodeMessage::Code { code, .. } => code.clone(),
            other => panic!("unexpected message {other:?}"),
        }
    }

    /// "Send a new code" for `submission`: the new request token and code.
    async fn resend(&self, submission: ApplicationSubmissionId) -> (LinkToken, String) {
        let confirmation = LinkToken::generate();
        self.run(&format!(
            "UPDATE application_submissions SET confirmation_token_sha256 = '{}'
             WHERE id = '{}'",
            confirmation_token_hash(confirmation.expose()),
            submission.as_uuid()
        ))
        .await;
        let requested = resend(
            &self.pool,
            self.org,
            confirmation.expose(),
            self.clock_now(),
        )
        .await
        .unwrap();
        let code = self
            .delivered_code(requested.challenge_id().expect("a code is requested"))
            .await;
        (requested.token().clone(), code)
    }

    pub(super) async fn by_code(&self, token: &LinkToken, code: &str) -> ByCode {
        let challenge = prove(&self.pool, &self.keys, token, code, false, &self.clock)
            .await
            .unwrap()
            .expect("the code is right");
        self.confirming().by_code(challenge).await.unwrap()
    }

    pub(super) async fn confirmed_by_code(&self, token: &LinkToken, code: &str) -> Confirmation {
        match self.by_code(token, code).await {
            ByCode::Confirmed(confirmation) => confirmation,
            other => panic!("unexpected {other:?}"),
        }
    }

    async fn staff_holder(&self, name: &str) -> CandidateId {
        self.staff_holder_in(self.unit, name).await
    }

    async fn staff_holder_in(&self, unit: BusinessUnitId, name: &str) -> CandidateId {
        let id = CandidateId::new();
        let valid = validate(
            CandidateDraft {
                full_name: name.to_owned(),
                email: None,
                phone: Some(PHONE.to_owned()),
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
                keys: &self.keys,
            },
        )
        .unwrap();
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        repo::candidates::create(
            &mut tx,
            &self.keys,
            unit,
            id,
            &valid,
            CreatedBy::User(self.actor),
            self.clock_now(),
            self.clock_now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        id
    }
}

#[tokio::test]
async fn a_code_creates_an_enrolled_candidate_holding_only_the_phone_and_grants() {
    let fixture = fixture().await;
    let pending = vec![ticked(&fixture, Purpose::TalentPool).await];
    let (_, token, code) = fixture.phone_submit("New Person", 'a', pending).await;

    let confirmed = fixture.confirmed_by_code(&token, &code).await;

    assert_eq!(confirmed.consent, ConsentResult::Granted);
    assert_eq!(confirmed.granted, [Purpose::TalentPool]);
    let created: i64 = fixture
        .scalar(&format!(
            "SELECT count(*) FROM candidates WHERE phone = '{PHONE}' AND email IS NULL
             AND phone_enrolled_at IS NOT NULL AND created_by ->> 'kind' = 'candidate'"
        ))
        .await;
    assert_eq!(created, 1);
    assert_eq!(fixture.count("identity_evidence_links").await, 1);
    let via: String = fixture
        .scalar("SELECT confirmed_via FROM application_submissions")
        .await;
    assert_eq!(via, "phone_code");
    // The code is used.
    assert!(
        prove(
            &fixture.pool,
            &fixture.keys,
            &token,
            &code,
            false,
            &fixture.clock
        )
        .await
        .unwrap()
        .is_none()
    );
}

#[tokio::test]
async fn a_code_attaches_to_a_recorded_holder_without_granting_on_an_unenrolled_phone() {
    let fixture = fixture().await;
    let holder = fixture.staff_holder("Staff Record").await;
    let pending = vec![ticked(&fixture, Purpose::TalentPool).await];
    let (_, token, code) = fixture.phone_submit("Other Name", 'a', pending).await;
    let candidates = fixture.count("candidates").await;

    let confirmed = fixture.confirmed_by_code(&token, &code).await;

    assert_eq!(confirmed.consent, ConsentResult::PortalOnly);
    assert!(confirmed.granted.is_empty());
    assert_eq!(fixture.count("candidates").await, candidates);
    assert_eq!(fixture.count("privacy_consents").await, 0);
    let attached: Uuid = fixture
        .scalar("SELECT candidate_id FROM application_submissions")
        .await;
    assert_eq!(attached, holder.as_uuid());
    let name: String = fixture
        .scalar(&format!(
            "SELECT full_name FROM candidates WHERE id = '{}'",
            holder.as_uuid()
        ))
        .await;
    assert_eq!(name, "Staff Record");
}

#[tokio::test]
async fn a_holder_that_took_the_number_after_the_code_was_sent_is_refused() {
    let fixture = fixture().await;
    let (_, token, code) = fixture.phone_submit("New Person", 'a', Vec::new()).await;
    fixture.staff_holder("Later Record").await;

    assert_eq!(fixture.by_code(&token, &code).await, ByCode::Invalid);

    assert_eq!(fixture.count("candidate_documents").await, 0);
    let used: i64 = fixture
        .scalar("SELECT count(*) FROM identity_challenges WHERE used_at IS NOT NULL")
        .await;
    assert_eq!(used, 1);
}

#[tokio::test]
async fn a_number_another_unit_holds_creates_the_candidate_without_recording_consent() {
    let fixture = fixture().await;
    let other = testing::create_business_unit(&fixture.pool, fixture.org, "Other").await;
    fixture.staff_holder_in(other, "Other Unit").await;
    let pending = vec![ticked(&fixture, Purpose::TalentPool).await];
    let (_, token, code) = fixture.phone_submit("New Person", 'a', pending).await;

    let confirmed = fixture.confirmed_by_code(&token, &code).await;

    assert_eq!(confirmed.consent, ConsentResult::NotRecorded);
    assert_eq!(fixture.count("privacy_consents").await, 0);
}

#[tokio::test]
async fn a_job_that_closed_refuses_the_code_and_keeps_nothing_that_was_submitted() {
    let fixture = fixture().await;
    let pending = vec![ticked(&fixture, Purpose::TalentPool).await];
    let (_, token, code) = fixture.phone_submit("New Person", 'a', pending).await;
    let candidates = fixture.count("candidates").await;
    fixture.run(CLOSE_JOB).await;
    let challenge = prove(
        &fixture.pool,
        &fixture.keys,
        &token,
        &code,
        false,
        &fixture.clock,
    )
    .await
    .unwrap()
    .expect("the code is right");

    let refused = fixture.confirming().by_code(challenge).await;

    assert!(
        matches!(refused, Err(ConfirmError::JobState(_))),
        "{refused:?}"
    );
    assert_eq!(fixture.count("candidates").await, candidates);
    for table in [
        "application_submissions",
        "identity_challenges",
        "candidate_documents",
        "privacy_consents",
    ] {
        assert_eq!(fixture.count(table).await, 0, "{table}");
    }
    assert_eq!(fixture.count("object_deletions").await, 1);
}

#[tokio::test]
async fn the_sixth_submission_confirmed_by_code_is_deleted_and_counted() {
    let fixture = fixture().await;
    for file in ['1', '2', '3', '4', '5'] {
        let (_, token, code) = fixture.phone_submit("New Person", file, Vec::new()).await;
        fixture.confirmed_by_code(&token, &code).await;
        fixture.clock.advance(Duration::from_secs(24 * 3600));
    }
    let (_, token, code) = fixture.phone_submit("New Person", '6', Vec::new()).await;
    let challenge = prove(
        &fixture.pool,
        &fixture.keys,
        &token,
        &code,
        false,
        &fixture.clock,
    )
    .await
    .unwrap()
    .expect("the code is right");

    let refused = fixture.confirming().by_code(challenge).await;

    assert!(
        matches!(refused, Err(ConfirmError::SubmissionCap)),
        "{refused:?}"
    );
    assert_eq!(fixture.count("application_submissions").await, 5);
    let cap: i64 = fixture
        .scalar("SELECT dropped_count FROM job_intake_drops WHERE reason = 'cap'")
        .await;
    assert_eq!(cap, 1);
}

/// ADR 0014 A2, the phone race: one record, one refusal, then an attach with a new code.
#[tokio::test]
async fn two_confirmations_of_one_new_phone_create_one_candidate_and_a_new_code_attaches() {
    let fixture = fixture().await;
    let (first, first_token, first_code) =
        fixture.phone_submit("New Person", 'a', Vec::new()).await;
    let (second, second_token, second_code) =
        fixture.phone_submit("New Person", 'b', Vec::new()).await;
    let candidates = fixture.count("candidates").await;

    let (one, other) = tokio::join!(
        fixture.by_code(&first_token, &first_code),
        fixture.by_code(&second_token, &second_code)
    );

    let refused = match (&one, &other) {
        (ByCode::Confirmed(_), ByCode::Invalid) => second,
        (ByCode::Invalid, ByCode::Confirmed(_)) => first,
        unexpected => panic!("unexpected {unexpected:?}"),
    };
    assert_eq!(fixture.count("candidates").await, candidates + 1);
    assert_eq!(fixture.count("candidate_documents").await, 1);
    let waiting: Uuid = fixture
        .scalar("SELECT id FROM application_submissions WHERE confirmed_at IS NULL")
        .await;
    assert_eq!(waiting, refused.as_uuid());

    // Past the number's send pause.
    fixture.clock.advance(Duration::from_secs(3600));
    let (token, code) = fixture.resend(refused).await;
    fixture.confirmed_by_code(&token, &code).await;

    assert_eq!(fixture.count("candidates").await, candidates + 1);
    assert_eq!(fixture.count("candidate_documents").await, 2);
}
