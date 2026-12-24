//! ATS-002 I3, stage 1 (ADR 0010 section 5, **Delivery claim**): the claim and both reservations
//! commit before the provider is called, one worker calls, and nothing is spent on a refusal.

use ats_core::candidates::identity::{DigestKeys, ProofKind};
use ats_core::candidates::{CandidateDraft, ValidCandidate, ValidationContext, validate};
use ats_core::country_packs::CountryCode;
use ats_core::db;
use ats_core::db::DbError;
use ats_core::email::BoxFuture;
use ats_core::identity::delivery::{
    Allowances, Dispatch, NotClaimed, Outcome, SubmissionContact, SubmissionDirectory,
    authorize_dispatch, claim, claim_in_scope, record_outcome, sweep_stale_claims,
};
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

fn t0() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct World {
    _db: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    keys: DigestKeys,
    user: ats_core::ids::UserId,
}

async fn world() -> World {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "delivery").await;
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
    async fn holder(&self, name: &str, phone: &str) -> CandidateId {
        self.holder_in(self.unit, name, phone).await
    }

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

    /// A sign-in challenge for `phone`, stored directly: the issue bucket is not under test here.
    async fn challenge(&self, phone: &str, expires: Timestamp) -> Uuid {
        let id = Uuid::new_v4();
        let digest = self
            .keys
            .proof_key_digest(self.org, ProofKind::Phone, phone);
        testing::system_execute(
            &self.pool,
            &format!(
                "INSERT INTO identity_challenges
                   (id, organization_id, purpose, phone_digest, token_sha256, code_nonce, locale,
                    created_at, expires_at)
                 VALUES ('{id}', '{}', 'portal_sign_in', '\\x{}', '\\x{}', '\\x{}', 'en-US',
                         '{}', '{expires}')",
                self.org.as_uuid(),
                hex(digest.as_bytes()),
                hex(&[id.as_bytes().as_slice(), id.as_bytes().as_slice()].concat()),
                hex(&id.as_bytes()[..]),
                t0(),
            ),
        )
        .await;
        id
    }

    async fn scalar(&self, sql: &str) -> String {
        testing::system_scalar(&self.pool, sql)
            .await
            .unwrap_or_default()
    }

    async fn delivery(&self, id: Uuid) -> String {
        self.scalar(&format!(
            "SELECT delivery || '/' || send_attempts || '/' || dispatched_attempt
                    || '/' || coalesce(reserved_lane, '-') || '/' || coalesce(reserved_day::text, '-')
             FROM identity_deliveries WHERE challenge_id = '{id}'"
        ))
        .await
    }

    async fn counters(&self) -> String {
        self.scalar(
            "SELECT coalesce(string_agg(public_sent || ',' || confirm_sent || ',' || notice_sent
                                        || ',' || recovery_sent, ';'), 'none')
             FROM identity_send_quota",
        )
        .await
    }

    async fn number_sends(&self) -> String {
        self.scalar("SELECT coalesce(sum(sends), 0)::text FROM identity_phone_sends")
            .await
    }

    fn at(&self, minutes: i64) -> Timestamp {
        t0().checked_add(SignedDuration::from_mins(minutes))
            .unwrap()
    }
}

fn expires() -> Timestamp {
    "2026-12-03T10:00:00Z".parse().unwrap()
}

#[tokio::test]
async fn a_held_number_is_claimed_with_its_holders_and_both_reservations() {
    let w = world().await;
    let holder = w.holder("Ana", "+14155550100").await;
    let id = w.challenge("+14155550100", expires()).await;
    let claimed = claim(&w.pool, id, t0()).await.unwrap().unwrap();
    assert_eq!(claimed.destination, "+14155550100");
    assert_eq!(claimed.attempt, 1);
    assert_eq!(w.delivery(id).await, "claimed/1/0/public/2026-12-01");
    assert_eq!(w.counters().await, "1,0,0,0");
    assert_eq!(w.number_sends().await, "1");
    let recorded = w
        .scalar(&format!(
            "SELECT candidate_id::text || '/' || phone_revision FROM identity_delivery_holders
             WHERE challenge_id = '{id}'"
        ))
        .await;
    assert_eq!(recorded, format!("{}/0", holder.as_uuid()));
}

#[tokio::test]
async fn a_number_nobody_holds_writes_no_delivery_row() {
    let w = world().await;
    let id = w.challenge("+14155550199", expires()).await;
    assert_eq!(
        claim(&w.pool, id, t0()).await.unwrap().unwrap_err(),
        NotClaimed::NoHolders
    );
    assert_eq!(w.delivery(id).await, "");
    assert_eq!(w.counters().await, "none");
}

#[tokio::test]
async fn a_revoked_or_expired_challenge_is_never_claimed_and_spends_no_slot() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let revoked = w.challenge("+14155550100", expires()).await;
    testing::system_execute(
        &w.pool,
        &format!("UPDATE identity_challenges SET used_at = now() WHERE id = '{revoked}'"),
    )
    .await;
    assert_eq!(
        claim(&w.pool, revoked, t0()).await.unwrap().unwrap_err(),
        NotClaimed::Gone
    );
    let expired = w.challenge("+14155550100", w.at(5)).await;
    assert_eq!(
        claim(&w.pool, expired, w.at(6)).await.unwrap().unwrap_err(),
        NotClaimed::Gone
    );
    assert_eq!(w.counters().await, "none");
    assert_eq!(w.number_sends().await, "0");
}

#[tokio::test]
async fn two_workers_claiming_one_challenge_make_one_claim() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let id = w.challenge("+14155550100", expires()).await;
    let (a, b) = tokio::join!(claim(&w.pool, id, t0()), claim(&w.pool, id, t0()));
    let wins = [a.unwrap(), b.unwrap()]
        .iter()
        .filter(|r| r.is_ok())
        .count();
    assert_eq!(wins, 1);
    assert_eq!(w.counters().await, "1,0,0,0");
    assert_eq!(w.number_sends().await, "1");
}

#[tokio::test]
async fn the_numbers_cap_then_the_lane_refuse_and_neither_counter_moves() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    // The ceiling of 100 gives sign-in 100 - 10 - 50 = 40; the number's own cap is 6 a day.
    testing::system_execute(
        &w.pool,
        "UPDATE organizations SET daily_code_send_ceiling = 100",
    )
    .await;
    for _ in 0..6 {
        let id = w.challenge("+14155550100", expires()).await;
        claim(&w.pool, id, t0()).await.unwrap().unwrap();
    }
    assert_eq!(w.counters().await, "6,0,0,0");
    let seventh = w.challenge("+14155550100", expires()).await;
    assert_eq!(
        claim(&w.pool, seventh, t0()).await.unwrap().unwrap_err(),
        NotClaimed::QuotaExhausted
    );
    assert_eq!(w.delivery(seventh).await, "quota_exhausted/0/0/-/-");
    assert_eq!(w.counters().await, "6,0,0,0");
    assert_eq!(w.number_sends().await, "6");

    // Another number is stopped by the lane: a ceiling of 20 leaves sign-in no allowance at all.
    w.holder("Bia", "+14155550101").await;
    testing::system_execute(
        &w.pool,
        "UPDATE organizations SET daily_code_send_ceiling = 20",
    )
    .await;
    testing::system_execute(&w.pool, "DELETE FROM identity_send_quota").await;
    let before = w.number_sends().await;
    let id = w.challenge("+14155550101", expires()).await;
    assert_eq!(
        claim(&w.pool, id, t0()).await.unwrap().unwrap_err(),
        NotClaimed::QuotaExhausted
    );
    assert_eq!(
        w.number_sends().await,
        before,
        "the number's cap is not spent by a lane refusal"
    );
    assert_eq!(w.counters().await, "none");
}

#[tokio::test]
async fn a_refused_send_retries_with_its_reservation_up_to_three_attempts() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let id = w.challenge("+14155550100", expires()).await;
    for attempt in 1..=3 {
        let claimed = claim(&w.pool, id, w.at(attempt)).await.unwrap().unwrap();
        assert_eq!(i64::from(claimed.attempt), attempt);
        assert_eq!(
            authorize_dispatch(&w.pool, id, w.at(attempt))
                .await
                .unwrap(),
            Dispatch::Go
        );
        assert!(
            record_outcome(&w.pool, id, Outcome::NotSent, w.at(attempt))
                .await
                .unwrap()
        );
    }
    // One reservation for three attempts, and the third NotSent ends it.
    assert_eq!(w.counters().await, "1,0,0,0");
    assert_eq!(w.number_sends().await, "1");
    assert_eq!(w.delivery(id).await, "failed/3/3/public/2026-12-01");
    assert_eq!(
        claim(&w.pool, id, w.at(4)).await.unwrap().unwrap_err(),
        NotClaimed::Taken
    );
}

#[tokio::test]
async fn a_claim_that_crosses_midnight_is_reserved_again_on_the_new_day() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let late: Timestamp = "2026-12-01T23:59:00Z".parse().unwrap();
    let after: Timestamp = "2026-12-02T00:01:00Z".parse().unwrap();
    let id = w
        .challenge("+14155550100", "2026-12-02T01:00:00Z".parse().unwrap())
        .await;
    claim(&w.pool, id, late).await.unwrap().unwrap();
    // The worker pauses across midnight: the last check refuses the call and sets pending.
    assert_eq!(
        authorize_dispatch(&w.pool, id, after).await.unwrap(),
        Dispatch::NewDay
    );
    assert_eq!(w.delivery(id).await, "pending/1/0/public/2026-12-01");
    claim(&w.pool, id, after).await.unwrap().unwrap();
    assert_eq!(w.delivery(id).await, "claimed/2/0/public/2026-12-02");
    // Both days stay counted.
    assert_eq!(w.counters().await, "1,0,0,0;1,0,0,0");
    assert_eq!(w.number_sends().await, "2");
}

#[tokio::test]
async fn the_last_check_refuses_a_revoked_or_expired_challenge() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let id = w.challenge("+14155550100", w.at(5)).await;
    claim(&w.pool, id, t0()).await.unwrap().unwrap();
    assert_eq!(
        authorize_dispatch(&w.pool, id, w.at(6)).await.unwrap(),
        Dispatch::Failed
    );
    assert_eq!(w.delivery(id).await, "failed/1/0/public/2026-12-01");
    assert_eq!(
        authorize_dispatch(&w.pool, id, w.at(6)).await.unwrap(),
        Dispatch::NotClaimed
    );
}

#[tokio::test]
async fn a_worker_that_stops_before_the_authorization_leaves_no_proof_before_or_after_the_sweep() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let id = w.challenge("+14155550100", expires()).await;
    claim(&w.pool, id, t0()).await.unwrap().unwrap();
    // Claimed, never authorized: dispatched_attempt (0) differs from send_attempts (1).
    assert_eq!(w.delivery(id).await, "claimed/1/0/public/2026-12-01");
    assert_eq!(
        sweep_stale_claims(&w.pool, w.at(1)).await.unwrap(),
        0,
        "a fresh claim stays"
    );
    assert_eq!(sweep_stale_claims(&w.pool, w.at(3)).await.unwrap(), 1);
    assert_eq!(w.delivery(id).await, "ambiguous/1/0/public/2026-12-01");
    // The sweep never turned a missing authorization into one.
    let authorized = w
        .scalar(&format!(
            "SELECT (dispatched_attempt = send_attempts)::text FROM identity_deliveries
             WHERE challenge_id = '{id}'"
        ))
        .await;
    assert_eq!(authorized, "false");
}

#[tokio::test]
async fn an_authorized_attempt_stays_authorized_when_the_outcome_is_written() {
    let w = world().await;
    w.holder("Ana", "+14155550100").await;
    let id = w.challenge("+14155550100", expires()).await;
    claim(&w.pool, id, t0()).await.unwrap().unwrap();
    assert_eq!(
        authorize_dispatch(&w.pool, id, t0()).await.unwrap(),
        Dispatch::Go
    );
    assert_eq!(w.delivery(id).await, "claimed/1/1/public/2026-12-01");
    assert!(
        record_outcome(&w.pool, id, Outcome::Sent, t0())
            .await
            .unwrap()
    );
    assert_eq!(w.delivery(id).await, "sent/1/1/public/2026-12-01");
    // The outcome is written once, from `claimed` only.
    assert!(
        !record_outcome(&w.pool, id, Outcome::Ambiguous, t0())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn the_allowances_split_the_ceiling_and_a_raise_adds_to_recovery_only() {
    assert_eq!(
        Allowances::of(200, 0),
        Allowances {
            public: 80,
            confirm: 50,
            notice: 50,
            recovery: 20
        }
    );
    assert_eq!(Allowances::of(200, 15).recovery, 35);
    assert_eq!(Allowances::of(200, 15).public, 80);
    // The reserve is at least 10 and sign-in never goes below zero.
    assert_eq!(
        Allowances::of(20, 0),
        Allowances {
            public: 0,
            confirm: 5,
            notice: 5,
            recovery: 10
        }
    );
}

/// A submission the directory knows: its unit and the number it was submitted with.
#[derive(Debug)]
struct OneSubmission {
    id: Uuid,
    unit: BusinessUnitId,
    phone: String,
}

impl SubmissionDirectory for OneSubmission {
    fn contact<'a>(
        &'a self,
        submission_id: Uuid,
    ) -> BoxFuture<'a, Result<Option<SubmissionContact>, DbError>> {
        Box::pin(async move {
            Ok((submission_id == self.id).then(|| SubmissionContact {
                business_unit_id: self.unit,
                phone: self.phone.clone(),
            }))
        })
    }
}

/// A `submission_confirm` challenge of `submission`, for `phone`, stored directly.
async fn submission_challenge(w: &World, submission: Uuid, phone: &str) -> Uuid {
    let id = Uuid::new_v4();
    let digest = w.keys.proof_key_digest(w.org, ProofKind::Phone, phone);
    let job = testing::pipeline::insert_job(&w.pool, w.org, w.unit).await;
    testing::system_execute(
        &w.pool,
        &format!(
            "INSERT INTO application_submissions
               (id, organization_id, business_unit_id, job_id, reference, contact_key_kind,
                contact_key_digest, submitted_contact, upload, confirmation_token_sha256,
                knockout_answers, knockout_flagged, privacy_notice, form_revision, source,
                pending_consents, created_at)
             VALUES ('{submission}', '{}', '{}', '{job}', '0123ABCD', 'phone', '\\x{}', '{{}}',
                     '{{}}', repeat('a', 64), '[]', false, '{{}}', 'r1', 'career_site', '[]', '{}')",
            w.org.as_uuid(),
            w.unit.as_uuid(),
            hex(digest.as_bytes()),
            t0(),
        ),
    )
    .await;
    testing::system_execute(
        &w.pool,
        &format!(
            "INSERT INTO identity_challenges
               (id, organization_id, purpose, submission_id, phone_digest, token_sha256,
                code_nonce, locale, created_at, expires_at)
             VALUES ('{id}', '{}', 'submission_confirm', '{submission}', '\\x{}', '\\x{}',
                     '\\x{}', 'en-US', '{}', '{}')",
            w.org.as_uuid(),
            hex(digest.as_bytes()),
            hex(&[id.as_bytes().as_slice(), id.as_bytes().as_slice()].concat()),
            hex(&id.as_bytes()[..]),
            t0(),
            expires(),
        ),
    )
    .await;
    id
}

#[tokio::test]
async fn a_confirmation_is_scoped_to_its_submission_unit_and_number() {
    let w = world().await;
    let berlin = testing::create_business_unit(&w.pool, w.org, "Berlin").await;
    let home = w.holder("Ana", "+14155550100").await;
    let remote = w.holder_in(berlin, "Bruno", "+14155550100").await;
    let submission = Uuid::new_v4();
    let id = submission_challenge(&w, submission, "+14155550100").await;
    // A staff write holds the other unit's candidate; the confirmation never waits for it.
    let mut held = w.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM candidates WHERE id = $1 FOR UPDATE")
        .bind(remote.as_uuid())
        .execute(&mut *held)
        .await
        .unwrap();
    let directory = OneSubmission {
        id: submission,
        unit: w.unit,
        phone: "+14155550999".to_owned(),
    };
    let claimed = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        claim_in_scope(&w.pool, id, t0(), &directory),
    )
    .await
    .expect("the claim waits for no candidate of another unit")
    .unwrap()
    .unwrap();
    // The destination is the submission's number, never a candidate's.
    assert_eq!(claimed.destination, "+14155550999");
    let holders = w
        .scalar(&format!(
            "SELECT coalesce(string_agg(candidate_id::text, ',' ORDER BY candidate_id), '')
             FROM identity_delivery_holders WHERE challenge_id = '{id}'"
        ))
        .await;
    assert_eq!(holders, home.to_string());
    held.rollback().await.unwrap();

    // A confirmation for a number no candidate holds is still delivered.
    let other = Uuid::new_v4();
    let unheld = submission_challenge(&w, other, "+14155550999").await;
    let directory = OneSubmission {
        id: other,
        unit: w.unit,
        phone: "+14155550999".to_owned(),
    };
    let claimed = claim_in_scope(&w.pool, unheld, t0(), &directory)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.destination, "+14155550999");
}
