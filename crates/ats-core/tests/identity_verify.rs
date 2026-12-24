//! ATS-002 I3, stage 1 (ADR 0010 section 5, **Verification**): the sending job, the proof and the
//! finalization of a sign-in code. A code opens a session only after its delivery was durably
//! authorized, only for a record that held the number when it was sent, and only once.

use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::auth::link_token::LinkToken;
use ats_core::candidates::identity::{DigestKeys, ProofKind};
use ats_core::candidates::{CandidateDraft, ValidCandidate, ValidationContext, validate};
use ats_core::country_packs::{CountryCode, NoticeLocale};
use ats_core::db;
use ats_core::identity::challenge::{Issued, SignInRequest, issue_sign_in};
use ats_core::identity::delivery::claim;
use ats_core::identity::send::{Delivered, Sender, deliver};
use ats_core::identity::verify::{Verified, prove, select, verify};
use ats_core::identity::{CodeMessage, RecordingCodeChannel};
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

fn t0() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

struct World {
    _db: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    keys: DigestKeys,
    user: ats_core::ids::UserId,
    channel: RecordingCodeChannel,
    clock: ManualClock,
}

async fn world() -> World {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "verify").await;
    let user = testing::insert_user(
        &pool,
        org,
        "owner@example.com",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    World {
        _db: test_db,
        pool,
        org,
        unit,
        keys: testing::digest_keys(),
        user,
        channel: RecordingCodeChannel::new(),
        clock: ManualClock::new(t0()),
    }
}

fn candidate(org: OrganizationId, keys: &DigestKeys, name: &str, phone: &str) -> ValidCandidate {
    validate(
        CandidateDraft {
            full_name: name.to_owned(),
            email: Some(format!("{}@example.com", name.to_lowercase())),
            phone: Some(phone.to_owned()),
            phone_country_code: None,
            tax_id: None,
            linkedin_url: None,
            postal_code: None,
            country_code: None,
            locale: None,
        },
        &ValidationContext {
            organization: org,
            unit_country: CountryCode::parse("US").unwrap(),
            keys,
        },
    )
    .unwrap()
}

impl World {
    async fn holder_in(&self, unit: BusinessUnitId, name: &str, phone: &str) -> CandidateId {
        let id = CandidateId::new();
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        repo::candidates::create(
            &mut tx,
            &self.keys,
            unit,
            id,
            &candidate(self.org, &self.keys, name, phone),
            CreatedBy::User(self.user),
            t0(),
            t0(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        id
    }

    async fn holder(&self, name: &str, phone: &str) -> CandidateId {
        self.holder_in(self.unit, name, phone).await
    }

    async fn request(&self, phone: &str) -> (Uuid, LinkToken) {
        let digest = self
            .keys
            .proof_key_digest(self.org, ProofKind::Phone, phone);
        let issued = issue_sign_in(
            &self.pool,
            SignInRequest {
                organization: self.org,
                digest,
                locale: NoticeLocale::EnUs,
                now: self.clock_now(),
            },
        )
        .await
        .unwrap();
        match issued {
            Issued::Stored {
                challenge_id,
                token,
            } => (challenge_id, token),
            Issued::Decoy { .. } => panic!("the request was throttled"),
        }
    }

    fn clock_now(&self) -> Timestamp {
        use ats_core::ai::Clock;
        self.clock.now()
    }

    async fn send(&self, id: Uuid) -> Delivered {
        let submissions = ats_core::identity::delivery::NoSubmissions;
        let sender = Sender {
            keys: &self.keys,
            channel: &self.channel,
            clock: &self.clock,
            origin: "https://ats.example.com",
            submissions: &submissions,
        };
        deliver(&self.pool, &sender, id).await.unwrap()
    }

    /// The code the channel was asked to send.
    fn sent_code(&self) -> String {
        match &self
            .channel
            .sent()
            .last()
            .expect("a message was sent")
            .message
        {
            CodeMessage::Code { code, .. } => code.clone(),
            other => panic!("unexpected message {other:?}"),
        }
    }

    /// The code of a challenge as a guesser who holds the key would derive it.
    async fn derived_code(&self, id: Uuid) -> String {
        let nonce = testing::system_scalar(
            &self.pool,
            &format!("SELECT encode(code_nonce, 'hex') FROM identity_challenges WHERE id = '{id}'"),
        )
        .await
        .unwrap();
        let nonce: Vec<u8> = (0..nonce.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&nonce[i..i + 2], 16).unwrap())
            .collect();
        self.keys.challenge_code(self.org, id, &nonce)
    }

    async fn verify(&self, token: &LinkToken, code: &str) -> Verified {
        verify(&self.pool, &self.keys, token, code, &self.clock)
            .await
            .unwrap()
    }

    async fn scalar(&self, sql: &str) -> String {
        testing::system_scalar(&self.pool, sql)
            .await
            .unwrap_or_default()
    }
}

#[tokio::test]
async fn a_delivered_code_opens_one_session_and_only_once() {
    let w = world().await;
    let ana = w.holder("Ana", "+14155550100").await;
    let (id, token) = w.request("+14155550100").await;
    assert_eq!(w.send(id).await, Delivered::Sent);
    let code = w.sent_code();
    let Verified::Session(opened) = w.verify(&token, &code).await else {
        panic!("the code did not open a session");
    };
    assert_eq!(opened.principal.candidate_id, ana);
    assert!(
        opened
            .principal
            .evidence_message_id
            .ends_with("@code.veytor.invalid")
    );
    assert_eq!(
        w.scalar("SELECT proof_method || '/' || proof_kind FROM portal_sessions")
            .await,
        "phone_code/phone"
    );
    assert_eq!(
        w.scalar("SELECT count(*)::text FROM identity_evidence_links")
            .await,
        "1"
    );
    // The same code a second time: the challenge is used.
    assert!(matches!(w.verify(&token, &code).await, Verified::Invalid));
    assert_eq!(
        w.scalar("SELECT count(*)::text FROM portal_sessions").await,
        "1"
    );
}

#[tokio::test]
async fn a_wrong_code_spends_an_attempt_and_five_attempts_end_the_challenge() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let (id, token) = w.request("+14155550100").await;
    w.send(id).await;
    let code = w.sent_code();
    let wrong = if code == "000000" { "000001" } else { "000000" };
    for _ in 0..5 {
        assert!(matches!(w.verify(&token, wrong).await, Verified::Invalid));
    }
    assert_eq!(
        w.scalar(&format!(
            "SELECT attempts::text FROM identity_challenges WHERE id = '{id}'"
        ))
        .await,
        "5"
    );
    // The correct code after the fifth attempt is refused.
    assert!(matches!(w.verify(&token, &code).await, Verified::Invalid));
    assert_eq!(
        w.scalar("SELECT count(*)::text FROM portal_sessions").await,
        "0"
    );
}

#[tokio::test]
async fn a_malformed_code_is_refused_like_a_wrong_one() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let (id, token) = w.request("+14155550100").await;
    w.send(id).await;
    for bad in ["", "12345", "1234567", "abcdef", "12 456"] {
        assert!(matches!(w.verify(&token, bad).await, Verified::Invalid));
    }
}

#[tokio::test]
async fn an_unknown_token_is_refused_and_charges_nothing() {
    let w = world().await;
    let (id, _token) = w.request("+14155550100").await;
    assert!(matches!(
        w.verify(&LinkToken::generate(), "123456").await,
        Verified::Invalid
    ));
    assert_eq!(
        w.scalar(&format!(
            "SELECT attempts::text FROM identity_challenges WHERE id = '{id}'"
        ))
        .await,
        "0"
    );
}

#[tokio::test]
async fn a_number_nobody_holds_is_never_sent_and_its_derived_code_opens_nothing() {
    let w = world().await;
    let (id, token) = w.request("+14155550199").await;
    assert_eq!(w.send(id).await, Delivered::NotSent);
    assert!(w.channel.sent().is_empty());
    let code = w.derived_code(id).await;
    assert!(matches!(w.verify(&token, &code).await, Verified::Invalid));
    assert_eq!(
        w.scalar("SELECT count(*)::text FROM portal_sessions").await,
        "0"
    );
}

#[tokio::test]
async fn a_claim_without_a_dispatch_authorization_is_no_proof_and_the_code_is_consumed() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let (id, token) = w.request("+14155550100").await;
    // The worker claimed and stopped before the last check: no provider call was authorized.
    claim(&w.pool, id, t0()).await.unwrap().unwrap();
    let code = w.derived_code(id).await;
    assert!(matches!(w.verify(&token, &code).await, Verified::Invalid));
    assert_eq!(
        w.scalar("SELECT count(*)::text FROM portal_sessions").await,
        "0"
    );
    assert_eq!(
        w.scalar("SELECT count(*)::text FROM identity_selections")
            .await,
        "0"
    );
    assert_eq!(
        w.scalar("SELECT count(*)::text FROM identity_evidence_links")
            .await,
        "0"
    );
    // The first rejection committed `used_at`: the same code stays rejected afterwards.
    assert_eq!(
        w.scalar(&format!(
            "SELECT (used_at IS NOT NULL)::text FROM identity_challenges WHERE id = '{id}'"
        ))
        .await,
        "true"
    );
    assert!(matches!(w.verify(&token, &code).await, Verified::Invalid));
}

#[tokio::test]
async fn a_code_for_a_queued_delivery_is_consumed_by_its_first_rejection() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let (id, token) = w.request("+14155550100").await;
    // No job has run: there is no delivery row at all.
    let code = w.derived_code(id).await;
    assert!(matches!(w.verify(&token, &code).await, Verified::Invalid));
    assert_eq!(
        w.scalar(&format!(
            "SELECT (used_at IS NOT NULL)::text FROM identity_challenges WHERE id = '{id}'"
        ))
        .await,
        "true"
    );
    // A later delivery transition does not revive it.
    w.send(id).await;
    assert!(matches!(w.verify(&token, &code).await, Verified::Invalid));
}

#[tokio::test]
async fn a_record_that_acquired_the_number_after_the_send_is_not_opened() {
    let w = world().await;
    let ana = w.holder("Ana", "+14155550100").await;
    let (id, token) = w.request("+14155550100").await;
    w.send(id).await;
    let code = w.sent_code();
    // Ana's phone was changed and restored: a new revision.
    testing::system_execute(
        &w.pool,
        &format!(
            "UPDATE candidates SET phone_revision = phone_revision + 1 WHERE id = '{}'",
            ana.as_uuid()
        ),
    )
    .await;
    assert!(matches!(w.verify(&token, &code).await, Verified::Invalid));
    assert_eq!(
        w.scalar("SELECT count(*)::text FROM portal_sessions").await,
        "0"
    );
}

#[tokio::test]
async fn a_code_that_expires_while_the_finalization_waits_consumes_nothing() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let (id, token) = w.request("+14155550100").await;
    w.send(id).await;
    let code = w.sent_code();
    let proved = prove(&w.pool, &w.keys, &token, &code, false, &w.clock)
        .await
        .unwrap();
    assert_eq!(proved, Some(id));
    // The clock moves past the 10 minutes between the two steps.
    w.clock.advance(Duration::from_secs(11 * 60));
    let finalized = ats_core::identity::verify::finalize(&w.pool, &w.keys, id, &w.clock)
        .await
        .unwrap();
    assert!(matches!(finalized, Verified::Invalid));
    assert_eq!(
        w.scalar(&format!(
            "SELECT (used_at IS NULL)::text FROM identity_challenges WHERE id = '{id}'"
        ))
        .await,
        "true"
    );
    assert_eq!(
        w.scalar("SELECT count(*)::text FROM portal_sessions").await,
        "0"
    );
}

#[tokio::test]
async fn a_number_held_in_two_units_offers_a_selection_that_works_once() {
    let w = world().await;
    let other = testing::create_business_unit(&w.pool, w.org, "Berlin").await;
    let ana = w.holder("Ana", "+14155550100").await;
    let bruno = w.holder_in(other, "Bruno", "+14155550100").await;
    let (id, token) = w.request("+14155550100").await;
    assert_eq!(w.send(id).await, Delivered::Sent);
    // One message for the number, not one per unit.
    assert_eq!(w.channel.sent().len(), 1);
    let code = w.sent_code();
    let Verified::Select(choices) = w.verify(&token, &code).await else {
        panic!("expected a selection");
    };
    assert_eq!(choices.len(), 2);
    assert_eq!(
        w.scalar("SELECT count(*)::text FROM portal_sessions").await,
        "0"
    );
    let berlin = choices
        .iter()
        .find(|choice| choice.business_unit_name == "Berlin")
        .unwrap();
    let Verified::Session(opened) = select(&w.pool, &w.keys, &berlin.token, &w.clock)
        .await
        .unwrap()
    else {
        panic!("the selection did not open a session");
    };
    assert_eq!(opened.principal.candidate_id, bruno);
    assert_ne!(opened.principal.candidate_id, ana);
    // A selection token is single use.
    assert!(matches!(
        select(&w.pool, &w.keys, &berlin.token, &w.clock)
            .await
            .unwrap(),
        Verified::Invalid
    ));
    assert!(matches!(
        select(&w.pool, &w.keys, &LinkToken::generate(), &w.clock)
            .await
            .unwrap(),
        Verified::Invalid
    ));
}

#[tokio::test]
async fn a_selection_expires_after_ten_minutes() {
    let w = world().await;
    let other = testing::create_business_unit(&w.pool, w.org, "Berlin").await;
    w.holder("Ana", "+14155550100").await;
    w.holder_in(other, "Bruno", "+14155550100").await;
    let (id, token) = w.request("+14155550100").await;
    w.send(id).await;
    let code = w.sent_code();
    let Verified::Select(choices) = w.verify(&token, &code).await else {
        panic!("expected a selection");
    };
    w.clock.advance(Duration::from_secs(11 * 60));
    assert!(matches!(
        select(&w.pool, &w.keys, &choices[0].token, &w.clock)
            .await
            .unwrap(),
        Verified::Invalid
    ));
    assert_eq!(
        w.scalar("SELECT count(*)::text FROM portal_sessions").await,
        "0"
    );
}

#[tokio::test]
async fn a_retry_after_a_definitive_refusal_sends_the_same_code_and_ambiguous_is_never_retried() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let (id, _token) = w.request("+14155550100").await;
    w.channel
        .fail_next(ats_core::identity::CodeSendError::NotSent);
    assert_eq!(w.send(id).await, Delivered::Sent);
    assert_eq!(w.sent_code(), w.derived_code(id).await);
    assert_eq!(w.channel.sent().len(), 1);

    let (second, _token) = w.request("+14155550100").await;
    w.channel
        .fail_next(ats_core::identity::CodeSendError::Ambiguous);
    assert_eq!(w.send(second).await, Delivered::Ambiguous);
    // A second run of the job never calls the provider again.
    assert_eq!(w.send(second).await, Delivered::NotSent);
    assert_eq!(w.channel.sent().len(), 1);
}

#[tokio::test]
async fn two_concurrent_verifications_of_one_code_open_at_most_one_session() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let (id, token) = w.request("+14155550100").await;
    w.send(id).await;
    let code = w.sent_code();
    let (a, b) = tokio::join!(w.verify(&token, &code), w.verify(&token, &code));
    let sessions = [&a, &b]
        .iter()
        .filter(|verified| matches!(verified, Verified::Session(_)))
        .count();
    assert_eq!(sessions, 1, "{a:?} {b:?}");
    assert_eq!(
        w.scalar("SELECT count(*)::text FROM portal_sessions").await,
        "1"
    );
}

#[tokio::test]
async fn a_failed_verification_completes_while_a_delivery_claim_is_held_open() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let (id, token) = w.request("+14155550100").await;
    w.send(id).await;
    let code = w.sent_code();
    let wrong = if code == "000000" { "000001" } else { "000000" };
    // A claim in flight holds its delivery row; verification must never wait for it.
    let mut held = w.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM identity_deliveries WHERE challenge_id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *held)
        .await
        .unwrap();
    let bound = Duration::from_secs(30);
    let held_number = tokio::time::timeout(bound, w.verify(&token, wrong))
        .await
        .expect("a failed verification of a held number waits for no delivery claim");
    assert!(matches!(held_number, Verified::Invalid));
    let (_, unheld) = w.request("+14155550199").await;
    let unheld_number = tokio::time::timeout(bound, w.verify(&unheld, wrong))
        .await
        .expect("a failed verification of an unheld number waits for no delivery claim");
    assert!(matches!(unheld_number, Verified::Invalid));
    held.rollback().await.unwrap();
}
