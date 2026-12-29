//! Confirming a submission through its email link (career-site-and-fast-apply §§7.6, 7.8).

use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::auth::link_token::LinkToken;
use ats_core::candidates::identity::{DigestKeys, ProofKind};
use ats_core::candidates::{CandidateDraft, ValidationContext, validate};
use ats_core::country_packs::CountryCode;
use ats_core::country_packs::CountryPackRegistry;
use ats_core::country_packs::privacy::{NoticeKind, NoticeLocale, Purpose};
use ats_core::db;
use ats_core::email::{
    BoxFuture, EmailError, EmailSender, Mailbox, OutboundEmail, SentEmail, SmtpSender,
};
use ats_core::fast_apply::delivery::ConfirmationMail;
use ats_core::pipeline::applications::{self, Move, MoveItem};
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::mailpit::Mailpit;
use ats_core::testing::until_waiters_on;

use ats_core::fast_apply::confirmation::{ConfirmError, Confirmation, Confirming, ConsentResult};
use ats_core::fast_apply::intake::{self, NewSubmission};
use ats_core::fast_apply::session::{self, EmailProof};
use ats_core::fast_apply::{
    ContactKeyKind, DocumentContentKind, PendingConsent, ShownPrivacyNotice, SubmissionSource,
    SubmissionUpload, SubmittedContact,
};
use ats_core::ids::{
    ApplicationId, ApplicationSubmissionId, BusinessUnitId, CandidateId, JobId, OrganizationId,
    PipelineStageId, UserId,
};
use ats_core::jobs::{DisqualifyingAnswer, KnockoutQuestion};
use ats_core::testing::{self, TestDatabase, pipeline::insert_application};
use jiff::Timestamp;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

const AT: &str = "2026-01-01T09:00:00Z";
const ORIGIN: &str = "https://ats.example.test";
const EMAIL: &str = "new@example.test";

#[path = "fast_apply_confirmation/archived.rs"]
mod archived;
#[path = "fast_apply_confirmation/attachment.rs"]
mod attachment;
#[path = "fast_apply_confirmation/closed.rs"]
mod closed;
#[path = "fast_apply_confirmation/cutoff.rs"]
mod cutoff;
#[path = "fast_apply_confirmation/erasure_races.rs"]
mod erasure_races;
#[path = "fast_apply_confirmation/lost_commit.rs"]
mod lost_commit;
#[path = "fast_apply_confirmation/mail.rs"]
mod mail;
#[path = "fast_apply_confirmation/phone.rs"]
mod phone;
#[path = "fast_apply_confirmation/phone_races.rs"]
mod phone_races;
#[path = "fast_apply_confirmation/privacy.rs"]
mod privacy;
#[path = "fast_apply_confirmation/purge.rs"]
mod purge;
#[path = "fast_apply_confirmation/referral.rs"]
mod referral;
#[path = "fast_apply_confirmation/talent_pool.rs"]
mod talent_pool;
#[path = "fast_apply_confirmation/tenants.rs"]
mod tenants;

/// The contact key of a test submission.
enum Key<'a> {
    Email(&'a str),
    Phone(&'a str, LinkToken),
}

struct Fixture {
    database: Arc<TestDatabase>,
    pool: PgPool,
    keys: DigestKeys,
    org: OrganizationId,
    unit: BusinessUnitId,
    job: JobId,
    clock: ManualClock,
    queue: testing::pipeline::TestStageEntryQueue,
    resumes: testing::resumes::RecordingResumeQueue,
    actor: UserId,
    interview_stage: Uuid,
    existing_application: Uuid,
}

fn now() -> Timestamp {
    AT.parse().unwrap()
}

async fn fixture() -> Fixture {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    organization(Arc::new(database), pool, "confirmation").await
}

/// A new organization of `database` with one open job and one application.
async fn organization(database: Arc<TestDatabase>, pool: PgPool, slug: &str) -> Fixture {
    let (org, unit) = testing::create_organization(&pool, slug).await;
    let actor = UserId::new();
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        actor,
        "Existing Person",
        "existing@example.test",
        now(),
    )
    .await;
    let inserted = insert_application(&pool, org, unit, candidate, actor, now()).await;
    let job = inserted.job_id;
    let queue = testing::pipeline::stage_entry_queue(&pool).await;
    let fixture = Fixture {
        database,
        pool,
        keys: testing::digest_keys(),
        org,
        unit,
        job: JobId::from_uuid(job),
        clock: ManualClock::new(now()),
        queue,
        resumes: Default::default(),
        actor,
        interview_stage: inserted.interview_stage_id,
        existing_application: inserted.application_id,
    };
    fixture
        .run(&format!(
            "UPDATE jobs SET status = 'open', opened_at = now() WHERE id = '{job}'"
        ))
        .await;
    fixture
}

impl Fixture {
    /// A second organization of the same database.
    async fn neighbor(&self) -> Fixture {
        organization(self.database.clone(), self.pool.clone(), "neighbor").await
    }

    async fn run(&self, sql: &str) {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn scalar<T>(&self, sql: &str) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap()
    }

    async fn count(&self, table: &str) -> i64 {
        self.scalar(&format!("SELECT count(*) FROM {table}")).await
    }

    /// Stores a submission under [`EMAIL`] with a file of the given hash digit.
    async fn submit(&self, name: &str, file: char) -> ApplicationSubmissionId {
        self.submit_with(EMAIL, name, file, &[], Vec::new()).await
    }

    /// Stores a submission that answers each of the job's `questions` with its disqualifying
    /// answer and ticks `pending`.
    async fn submit_with(
        &self,
        email: &str,
        name: &str,
        file: char,
        questions: &[KnockoutQuestion],
        pending: Vec<PendingConsent>,
    ) -> ApplicationSubmissionId {
        self.store_submission(Key::Email(email), name, file, questions, pending)
            .await
            .0
    }

    async fn store_submission(
        &self,
        contact: Key<'_>,
        name: &str,
        file: char,
        questions: &[KnockoutQuestion],
        pending: Vec<PendingConsent>,
    ) -> (ApplicationSubmissionId, intake::Outcome) {
        self.store_attributed(contact, name, file, questions, pending, (None, None))
            .await
    }

    /// Stores a submission whose page URL held `ref` and `utm_source`.
    async fn store_attributed(
        &self,
        contact: Key<'_>,
        name: &str,
        file: char,
        questions: &[KnockoutQuestion],
        pending: Vec<PendingConsent>,
        (referral_code, utm_source): (Option<&str>, Option<&str>),
    ) -> (ApplicationSubmissionId, intake::Outcome) {
        let orphan = Uuid::new_v4();
        let key = format!("orgs/{}/resumes/{orphan}", self.org.as_uuid());
        self.run(&format!(
            "INSERT INTO upload_orphans (id, organization_id, business_unit_id, object_key,
                 created_at) VALUES ('{orphan}', '{}', '{}', '{key}', now())",
            self.org.as_uuid(),
            self.unit.as_uuid()
        ))
        .await;
        let id = ApplicationSubmissionId::from_uuid(Uuid::new_v4());
        let (kind, proof, value, challenge_token) = match contact {
            Key::Email(email) => (ContactKeyKind::Email, ProofKind::Email, email, None),
            Key::Phone(phone, token) => {
                (ContactKeyKind::Phone, ProofKind::Phone, phone, Some(token))
            }
        };
        let digest = self.keys.proof_key_digest(self.org, proof, value);
        let email = (proof == ProofKind::Email).then(|| value.to_owned());
        let phone = (proof == ProofKind::Phone).then(|| value.to_owned());
        let new = NewSubmission {
            id,
            business_unit_id: self.unit,
            job_id: Some(self.job),
            orphan_id: orphan,
            reference: "ABCD1234".to_owned(),
            contact_key_kind: kind,
            contact_key_digest: digest.to_array(),
            submitted_contact: SubmittedContact {
                full_name: name.to_owned(),
                email,
                phone,
                linkedin_url: None,
                country_code: None,
            },
            tax_id: None,
            upload: SubmissionUpload {
                object_key: key,
                content_kind: DocumentContentKind::Pdf,
                size_bytes: 10,
                sha256: file.to_string().repeat(64),
                file_name: Some("cv.pdf".to_owned()),
            },
            confirmation_token_sha256: challenge_token.as_ref().map(|_| "0".repeat(64)),
            challenge_token,
            form_revision: self.keys.form_revision(self.org, questions),
            answers: questions
                .iter()
                .map(|question| (question.id, question.disqualifying_answer))
                .collect(),
            privacy_notice: ShownPrivacyNotice {
                pack: "generic".to_owned(),
                version: 1,
                locale: NoticeLocale::EnUs,
                sha256: "0".repeat(64),
            },
            source: match utm_source {
                Some(_) => SubmissionSource::JobBoard,
                None => SubmissionSource::CareerSite,
            },
            source_detail: utm_source.map(str::to_owned),
            referral_code: referral_code.map(str::to_owned),
            pending_consents: pending,
        };
        let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
        let outcome = intake::store(
            &self.pool,
            &self.keys,
            self.org,
            &new,
            ip,
            ORIGIN,
            self.clock_now(),
        )
        .await
        .unwrap();
        (id, outcome)
    }

    fn clock_now(&self) -> Timestamp {
        ats_core::ai::Clock::now(&self.clock)
    }

    /// The token of the link that was queued for `submission`.
    async fn link(&self, submission: ApplicationSubmissionId) -> LinkToken {
        let where_ = format!(
            "FROM confirmation_email_outbox WHERE application_submission_id = '{}'",
            submission.as_uuid()
        );
        let link: Uuid = self
            .scalar(&format!("SELECT portal_link_id {where_}"))
            .await;
        let nonce: Vec<u8> = self.scalar(&format!("SELECT token_nonce {where_}")).await;
        self.keys.confirmation_token(self.org, link, &nonce)
    }

    async fn session(&self, submission: ApplicationSubmissionId) -> EmailProof {
        let token = self.link(submission).await;
        EmailProof::Confirmation(
            session::redeem(&self.pool, &token, &self.clock)
                .await
                .unwrap(),
        )
    }

    fn confirming(&self) -> Confirming<'_> {
        Confirming {
            pool: &self.pool,
            keys: &self.keys,
            queue: &self.queue,
            resumes: &self.resumes,
            clock: &self.clock,
            trace_id: None,
            privacy_profile: CountryPackRegistry::privacy_profile,
        }
    }

    async fn confirm(
        &self,
        proof: &EmailProof,
        submission: ApplicationSubmissionId,
    ) -> Result<Confirmation, ConfirmError> {
        self.confirming().by_email(proof, submission).await
    }
}

#[tokio::test]
async fn redeeming_a_link_confirms_nothing_and_lists_what_the_email_may_confirm() {
    let fixture = fixture().await;
    let first = fixture.submit("New Person", 'a').await;
    fixture.clock.advance(Duration::from_secs(60));
    let second = fixture.submit("Other Name", 'b').await;
    let candidates = fixture.count("candidates").await;

    let proof = fixture.session(first).await;
    let listing = session::list(&fixture.pool, &fixture.keys, &proof, fixture.clock_now())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(listing.linked, Some(first));
    let ids: Vec<_> = listing.items.iter().map(|item| item.id).collect();
    assert_eq!(ids, [second, first]);
    assert_eq!(fixture.count("candidates").await, candidates);
    let token = fixture.link(first).await;
    assert!(
        session::redeem(&fixture.pool, &token, &fixture.clock)
            .await
            .is_err(),
        "a link works once"
    );
    fixture.clock.advance(Duration::from_secs(30 * 60));
    assert!(
        session::list(&fixture.pool, &fixture.keys, &proof, fixture.clock_now())
            .await
            .unwrap()
            .is_none()
    );
    let _ = &fixture.database;
}

#[tokio::test]
async fn a_confirmation_creates_a_candidate_holding_only_the_proven_email() {
    let fixture = fixture().await;
    let submission = fixture.submit("New Person", 'a').await;
    let proof = fixture.session(submission).await;
    let applications = fixture.count("applications").await;

    let confirmed = fixture.confirm(&proof, submission).await.unwrap();

    assert_eq!(confirmed.consent, ConsentResult::NoneTicked);
    let created: i64 = fixture
        .scalar(&format!(
            "SELECT count(*) FROM candidates WHERE email = '{EMAIL}' AND phone IS NULL
             AND created_by ->> 'kind' = 'candidate'"
        ))
        .await;
    assert_eq!(created, 1);
    // The public application writes the stored search key with the name and the email.
    let stale: i64 = fixture
        .scalar(
            "SELECT count(*) FROM candidates
             WHERE public.talvoro_candidate_search_key(full_name, email)
                 IS DISTINCT FROM search_key",
        )
        .await;
    assert_eq!(stale, 0);
    assert_eq!(fixture.count("applications").await, applications + 1);
    // The public application is counted on the board (ADR 0008 §6).
    let differences: i64 = fixture
        .scalar(ats_core::pipeline::counts::RECOUNT_DIFFERENCES)
        .await;
    assert_eq!(differences, 0);
    assert_eq!(fixture.count("candidate_documents").await, 1);
    let source: String = fixture
        .scalar("SELECT source FROM applications WHERE source <> 'staff'")
        .await;
    assert_eq!(source, "career_site");
    // Idempotent.
    let again = fixture.confirm(&proof, submission).await.unwrap();
    assert_eq!(again, confirmed);
    assert_eq!(fixture.count("candidate_documents").await, 1);
}

#[tokio::test]
async fn a_second_submission_resubmits_and_reuses_an_identical_file() {
    let fixture = fixture().await;
    let first = fixture.submit("New Person", 'a').await;
    let second = fixture.submit("Another Name", 'a').await;
    let proof = fixture.session(first).await;
    fixture.confirm(&proof, first).await.unwrap();
    let applications = fixture.count("applications").await;

    fixture.confirm(&proof, second).await.unwrap();

    assert_eq!(fixture.count("applications").await, applications);
    assert_eq!(fixture.count("candidate_documents").await, 2);
    let objects: i64 = fixture
        .scalar("SELECT count(DISTINCT object_key) FROM candidate_documents")
        .await;
    assert_eq!(objects, 1);
    assert_eq!(fixture.count("object_deletions").await, 1);
    let mismatch: Vec<String> = fixture
        .scalar(&format!(
            "SELECT identity_mismatch FROM application_submissions WHERE id = '{}'",
            second.as_uuid()
        ))
        .await;
    assert_eq!(mismatch, ["full_name"]);
}

#[tokio::test]
async fn the_sixth_submission_of_an_application_is_deleted_and_counted() {
    let fixture = fixture().await;
    let mut submissions = Vec::new();
    for file in ['1', '2', '3', '4', '5'] {
        submissions.push(fixture.submit("New Person", file).await);
        fixture.clock.advance(Duration::from_secs(3600));
    }
    let proof = fixture.session(submissions[0]).await;
    for submission in &submissions {
        fixture.clock.advance(Duration::from_secs(1));
        fixture.confirm(&proof, *submission).await.unwrap();
    }
    // A new day: the address has its email allowance again.
    fixture.clock.advance(Duration::from_secs(24 * 3600));
    let sixth = fixture.submit("New Person", '6').await;
    let proof = fixture.session(sixth).await;

    let refused = fixture.confirm(&proof, sixth).await;

    assert!(
        matches!(refused, Err(ConfirmError::SubmissionCap)),
        "{refused:?}"
    );
    let cap: i64 = fixture
        .scalar("SELECT dropped_count FROM job_intake_drops WHERE reason = 'cap'")
        .await;
    assert_eq!(cap, 1);
    assert_eq!(fixture.count("application_submissions").await, 5);
}

#[tokio::test]
async fn a_job_that_closed_keeps_nothing_that_was_submitted() {
    let fixture = fixture().await;
    let submission = fixture.submit("New Person", 'a').await;
    let proof = fixture.session(submission).await;
    let candidates = fixture.count("candidates").await;
    fixture
        .run("UPDATE jobs SET status = 'closed', closed_at = now()")
        .await;

    let refused = fixture.confirm(&proof, submission).await;

    assert!(
        matches!(refused, Err(ConfirmError::JobState(_))),
        "{refused:?}"
    );
    assert_eq!(fixture.count("candidates").await, candidates);
    for table in [
        "application_submissions",
        "application_confirmation_sessions",
        "portal_links",
        "confirmation_email_outbox",
    ] {
        assert_eq!(fixture.count(table).await, 0, "{table}");
    }
    assert_eq!(fixture.count("object_deletions").await, 1);
    let reason: String = fixture
        .scalar(
            "SELECT details ->> 'reason' FROM audit_logs
             WHERE action = 'application.submission_dropped'",
        )
        .await;
    assert_eq!(reason, "job_closed");
}

#[tokio::test]
async fn an_expired_submission_cannot_be_confirmed() {
    let fixture = fixture().await;
    let submission = fixture.submit("New Person", 'a').await;
    let proof = fixture.session(submission).await;
    fixture.clock.advance(Duration::from_secs(29 * 60));
    fixture
        .run("UPDATE application_submissions SET created_at = created_at - interval '48 hours'")
        .await;

    let refused = fixture.confirm(&proof, submission).await;

    assert!(
        matches!(refused, Err(ConfirmError::NotFound)),
        "{refused:?}"
    );
}

/// The unit's current notice of `purpose`, ticked.
async fn ticked(fixture: &Fixture, purpose: Purpose) -> PendingConsent {
    let country: String = fixture
        .scalar(&format!(
            "SELECT country_code FROM business_units WHERE id = '{}'",
            fixture.unit.as_uuid()
        ))
        .await;
    let profile =
        ats_core::candidates::effective_profile(CountryCode::parse(&country).unwrap(), None);
    let notice = profile
        .notices
        .get(NoticeKind::Purpose(purpose), NoticeLocale::EnUs);
    PendingConsent {
        purpose,
        notice_pack_id: notice.pack().as_str().to_owned(),
        notice_version: notice.version(),
        notice_sha256: notice.sha256_hex(),
        locale: notice.locale(),
    }
}

#[tokio::test]
async fn a_ticked_purpose_is_granted_only_at_the_confirmation_with_the_link_as_evidence() {
    let fixture = fixture().await;
    let current = ticked(&fixture, Purpose::AiScoring).await;
    let mut changed = ticked(&fixture, Purpose::TalentPool).await;
    changed.notice_sha256 = "0".repeat(64);
    let submission = fixture
        .submit_with(EMAIL, "New Person", 'a', &[], vec![current, changed])
        .await;
    let proof = fixture.session(submission).await;
    assert_eq!(fixture.count("privacy_consents").await, 0);

    let confirmed = fixture.confirm(&proof, submission).await.unwrap();

    assert_eq!(confirmed.consent, ConsentResult::Granted);
    assert_eq!(confirmed.granted, [Purpose::AiScoring]);
    let granted: i64 = fixture
        .scalar(
            "SELECT count(*) FROM privacy_consents WHERE purpose = 'ai_scoring'
             AND source = 'application_form' AND evidence_message_id IS NOT NULL",
        )
        .await;
    assert_eq!(granted, 1);
    assert_eq!(fixture.count("privacy_consents").await, 1);
    assert_eq!(
        fixture.confirm(&proof, submission).await.unwrap(),
        confirmed
    );
}

#[tokio::test]
async fn a_submission_to_a_staff_application_changes_nothing_at_application_level() {
    let fixture = fixture().await;
    let question = KnockoutQuestion {
        id: Uuid::new_v4(),
        question: "Can you work on site?".to_owned(),
        disqualifying_answer: DisqualifyingAnswer::No,
    };
    fixture
        .run(&format!(
            "UPDATE jobs SET knockout_questions = '{}'::jsonb WHERE id = '{}'",
            serde_json::to_string(std::slice::from_ref(&question)).unwrap(),
            fixture.job.as_uuid()
        ))
        .await;
    let consent = ticked(&fixture, Purpose::AiScoring).await;
    let submission = fixture
        .submit_with(
            "existing@example.test",
            "Existing Person",
            'a',
            std::slice::from_ref(&question),
            vec![consent],
        )
        .await;
    let proof = fixture.session(submission).await;
    let stage: Uuid = fixture
        .scalar("SELECT current_stage_id FROM applications")
        .await;

    let confirmed = fixture.confirm(&proof, submission).await.unwrap();

    assert_eq!(confirmed.granted, [Purpose::AiScoring]);
    assert_eq!(fixture.count("applications").await, 1);
    let unchanged: i64 = fixture
        .scalar(&format!(
            "SELECT count(*) FROM applications WHERE source = 'staff'
             AND NOT knockout_flagged AND current_stage_id = '{stage}'"
        ))
        .await;
    assert_eq!(unchanged, 1);
    let flagged: i64 = fixture
        .scalar(
            "SELECT count(*) FROM application_submissions
             WHERE knockout_flagged AND confirmed_at IS NOT NULL AND kind = 'resubmission'",
        )
        .await;
    assert_eq!(flagged, 1);
}

#[tokio::test]
async fn two_confirmations_of_the_same_new_email_create_one_candidate() {
    let fixture = fixture().await;
    let first = fixture.submit("New Person", 'a').await;
    let second = fixture.submit("New Person", 'b').await;
    let first_proof = fixture.session(first).await;
    let second_proof = fixture.session(second).await;

    let (one, other) = tokio::join!(
        fixture.confirm(&first_proof, first),
        fixture.confirm(&second_proof, second)
    );

    one.unwrap();
    other.unwrap();
    let created: i64 = fixture
        .scalar(&format!(
            "SELECT count(*) FROM candidates WHERE email = '{EMAIL}'"
        ))
        .await;
    assert_eq!(created, 1);
    assert_eq!(fixture.count("applications").await, 2);
    assert_eq!(fixture.count("candidate_documents").await, 2);
}

/// A transaction that holds the lock of `sql`, so that a racing request stops at that point.
async fn hold(fixture: &Fixture, sql: &str) -> (Transaction<'static, Postgres>, i32) {
    let mut tx = fixture.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query(sql).execute(&mut *tx).await.unwrap();
    (tx, pid)
}

fn lock_submission(id: ApplicationSubmissionId) -> String {
    format!(
        "SELECT 1 FROM application_submissions WHERE id = '{}' FOR UPDATE",
        id.as_uuid()
    )
}

/// An email link session and an ordinary email portal session of one submission's email.
#[derive(Debug, Clone, Copy)]
enum SessionKind {
    Confirmation,
    Portal,
}

const SESSION_KINDS: [SessionKind; 2] = [SessionKind::Confirmation, SessionKind::Portal];

/// A submission under the existing candidate's email and a session of `kind` that may
/// confirm it.
async fn pending(kind: SessionKind) -> (Fixture, ApplicationSubmissionId, EmailProof) {
    let fixture = fixture().await;
    let submission = fixture
        .submit_with(
            "existing@example.test",
            "Existing Person",
            'a',
            &[],
            Vec::new(),
        )
        .await;
    let proof = match kind {
        SessionKind::Confirmation => fixture.session(submission).await,
        SessionKind::Portal => {
            let candidate: Uuid = fixture.scalar("SELECT id FROM candidates").await;
            let (_, token) = testing::insert_portal_session(
                &fixture.pool,
                fixture.org,
                fixture.unit,
                CandidateId::from_uuid(candidate),
                "portal@example.test",
                now(),
            )
            .await;
            EmailProof::Portal(token)
        }
    };
    (fixture, submission, proof)
}

async fn sign_out(fixture: &Fixture, proof: &EmailProof) {
    let (portal, confirmation) = match proof {
        EmailProof::Portal(token) => (Some(token), None),
        EmailProof::Confirmation(token) => (None, Some(token)),
    };
    session::sign_out(&fixture.pool, portal, confirmation, fixture.clock_now())
        .await
        .unwrap();
}

async fn assert_nothing_confirmed(fixture: &Fixture) {
    assert_eq!(fixture.count("candidate_documents").await, 0);
    assert_eq!(fixture.count("privacy_consents").await, 0);
    assert_eq!(fixture.count("applications").await, 1);
    let confirmed: i64 = fixture
        .scalar("SELECT count(*) FROM application_submissions WHERE confirmed_at IS NOT NULL")
        .await;
    assert_eq!(confirmed, 0);
}

#[tokio::test]
async fn a_session_revoked_while_the_confirmation_waits_confirms_nothing() {
    for kind in SESSION_KINDS {
        let (fixture, submission, proof) = pending(kind).await;
        let (held, pid) = hold(&fixture, &lock_submission(submission)).await;

        let (result, ()) = tokio::join!(fixture.confirm(&proof, submission), async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            sign_out(&fixture, &proof).await;
            held.commit().await.unwrap();
        });

        assert!(
            matches!(result, Err(ConfirmError::Unauthenticated)),
            "{kind:?}: {result:?}"
        );
        assert_nothing_confirmed(&fixture).await;
    }
}

#[tokio::test]
async fn a_session_that_expires_while_the_confirmation_waits_confirms_nothing() {
    for kind in SESSION_KINDS {
        let (fixture, submission, proof) = pending(kind).await;
        let (held, pid) = hold(&fixture, &lock_submission(submission)).await;

        let (result, ()) = tokio::join!(fixture.confirm(&proof, submission), async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            fixture.clock.advance(Duration::from_secs(24 * 60 * 60));
            held.commit().await.unwrap();
        });

        assert!(
            matches!(result, Err(ConfirmError::Unauthenticated)),
            "{kind:?}: {result:?}"
        );
        assert_nothing_confirmed(&fixture).await;
    }
}

#[tokio::test]
async fn a_session_that_expires_while_its_own_row_is_held_confirms_nothing() {
    for kind in SESSION_KINDS {
        let (fixture, submission, proof) = pending(kind).await;
        let table = match kind {
            SessionKind::Confirmation => "application_confirmation_sessions",
            SessionKind::Portal => "portal_sessions",
        };
        let (held, pid) = hold(&fixture, &format!("SELECT 1 FROM {table} FOR UPDATE")).await;

        let (result, ()) = tokio::join!(fixture.confirm(&proof, submission), async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            fixture.clock.advance(Duration::from_secs(24 * 60 * 60));
            held.commit().await.unwrap();
        });

        assert!(
            matches!(result, Err(ConfirmError::Unauthenticated)),
            "{kind:?}: {result:?}"
        );
        assert_nothing_confirmed(&fixture).await;
    }
}

#[tokio::test]
async fn a_confirmation_that_holds_its_session_commits_before_a_revocation() {
    for kind in SESSION_KINDS {
        let (fixture, submission, proof) = pending(kind).await;
        // The documents are written after the session is locked.
        let (held, pid) = hold(&fixture, "LOCK TABLE candidate_documents IN SHARE MODE").await;

        let (result, (), ()) = tokio::join!(
            fixture.confirm(&proof, submission),
            async {
                until_waiters_on(&fixture.pool, pid, 1).await;
                sign_out(&fixture, &proof).await;
            },
            async {
                until_waiters_on(&fixture.pool, pid, 2).await;
                held.commit().await.unwrap();
            }
        );

        result.unwrap_or_else(|error| panic!("{kind:?}: {error:?}"));
        assert_eq!(fixture.count("candidate_documents").await, 1);
    }
}

#[tokio::test]
async fn a_revoked_or_expired_session_lists_nothing() {
    for kind in SESSION_KINDS {
        let (fixture, _, proof) = pending(kind).await;
        let listed = session::list(&fixture.pool, &fixture.keys, &proof, fixture.clock_now())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(listed.items.len(), 1, "{kind:?}");

        let later = now()
            .checked_add(jiff::SignedDuration::from_hours(24))
            .unwrap();
        let expired = session::list(&fixture.pool, &fixture.keys, &proof, later)
            .await
            .unwrap();
        assert!(expired.is_none(), "{kind:?}");

        sign_out(&fixture, &proof).await;
        let revoked = session::list(&fixture.pool, &fixture.keys, &proof, fixture.clock_now())
            .await
            .unwrap();
        assert!(revoked.is_none(), "{kind:?}");
    }
}

const CLOSE_JOB: &str = "UPDATE jobs SET status = 'closed', closed_at = now()";

#[tokio::test]
async fn a_closure_that_wins_leaves_no_attachment() {
    let (fixture, submission, proof) = pending(SessionKind::Confirmation).await;
    let (held, pid) = hold(&fixture, CLOSE_JOB).await;

    let (result, ()) = tokio::join!(fixture.confirm(&proof, submission), async {
        until_waiters_on(&fixture.pool, pid, 1).await;
        held.commit().await.unwrap();
    });

    assert!(
        matches!(result, Err(ConfirmError::JobState(_))),
        "{result:?}"
    );
    assert_eq!(fixture.count("candidate_documents").await, 0);
    assert_eq!(fixture.count("application_submissions").await, 0);
}

#[tokio::test]
async fn a_confirmation_that_wins_commits_before_the_closure() {
    let (fixture, submission, proof) = pending(SessionKind::Confirmation).await;
    let (held, pid) = hold(&fixture, "LOCK TABLE candidate_documents IN SHARE MODE").await;

    let (result, (), ()) = tokio::join!(
        fixture.confirm(&proof, submission),
        async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            fixture.run(CLOSE_JOB).await;
        },
        async {
            until_waiters_on(&fixture.pool, pid, 2).await;
            held.commit().await.unwrap();
        }
    );

    result.unwrap();
    assert_eq!(fixture.count("candidate_documents").await, 1);
}

/// Staff move the existing application to the interview stage.
async fn move_to_interview(fixture: &Fixture, from: Uuid) {
    move_application(fixture, fixture.existing_application, from).await;
}

async fn move_application(fixture: &Fixture, application: Uuid, from: Uuid) {
    let revision: i64 = fixture
        .scalar(&format!(
            "SELECT revision FROM applications WHERE id = '{application}'"
        ))
        .await;
    let mut tx = testing::tenant_tx(&fixture.pool, fixture.org).await;
    applications::move_stage(
        &mut tx,
        fixture.unit,
        Move {
            job: None,
            to_stage: PipelineStageId::from_uuid(fixture.interview_stage),
            items: vec![MoveItem {
                application: ApplicationId::from_uuid(application),
                from_stage: PipelineStageId::from_uuid(from),
                expected_revision: revision,
            }],
            moved_by: CreatedBy::User(fixture.actor),
            trace_id: None,
            at: now(),
            candidate_message_provenance: None,
        },
        &fixture.queue,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_resubmission_and_a_pipeline_move_keep_the_stage_the_pipeline_set_in_both_orders() {
    for confirmation_first in [true, false] {
        let (fixture, submission, proof) = pending(SessionKind::Confirmation).await;
        let from: Uuid = fixture
            .scalar("SELECT current_stage_id FROM applications")
            .await;
        let (held, pid) = hold(&fixture, "SELECT 1 FROM applications FOR UPDATE").await;
        let confirm = async {
            if !confirmation_first {
                until_waiters_on(&fixture.pool, pid, 1).await;
            }
            fixture.confirm(&proof, submission).await
        };
        let movement = async {
            if confirmation_first {
                until_waiters_on(&fixture.pool, pid, 1).await;
            }
            move_to_interview(&fixture, from).await;
        };

        let (result, (), ()) = tokio::join!(confirm, movement, async {
            until_waiters_on(&fixture.pool, pid, 2).await;
            held.commit().await.unwrap();
        });

        result.unwrap();
        let stage: Uuid = fixture
            .scalar("SELECT current_stage_id FROM applications")
            .await;
        assert_eq!(stage, fixture.interview_stage);
        assert_eq!(fixture.count("candidate_documents").await, 1);
    }
}

#[tokio::test]
async fn a_session_of_one_organization_reaches_no_submission_of_another() {
    let (fixture, submission, proof) = pending(SessionKind::Confirmation).await;
    let (other, other_submission, other_proof) = pending(SessionKind::Confirmation).await;

    let crossed = fixture.confirm(&proof, other_submission).await;
    assert!(
        matches!(crossed, Err(ConfirmError::NotFound)),
        "{crossed:?}"
    );
    let unknown = other.confirm(&proof, submission).await;
    assert!(
        matches!(unknown, Err(ConfirmError::Unauthenticated)),
        "{unknown:?}"
    );
    assert_nothing_confirmed(&fixture).await;
    assert_nothing_confirmed(&other).await;
    other.confirm(&other_proof, other_submission).await.unwrap();
}

/// Sends through Mailpit and keeps the Message-ID of each accepted email.
struct Sent {
    smtp: SmtpSender,
    message_ids: Mutex<Vec<String>>,
}

impl EmailSender for Sent {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            let sent = self.smtp.send(email).await?;
            self.message_ids
                .lock()
                .unwrap()
                .push(sent.message_id.clone());
            Ok(sent)
        })
    }
}

#[tokio::test]
async fn the_link_in_the_delivered_email_opens_the_session_and_confirms_nothing() {
    let fixture = fixture().await;
    let mailpit = Mailpit::from_env();
    let sender = Arc::new(Sent {
        smtp: SmtpSender::new(
            &mailpit.smtp_settings(),
            Mailbox::new("no-reply@veytor.test").unwrap(),
        )
        .unwrap(),
        message_ids: Mutex::new(Vec::new()),
    });
    let submission = fixture.submit("New Person", 'a').await;
    let mail = ConfirmationMail::new(
        fixture.pool.clone(),
        fixture.keys.clone(),
        sender.clone(),
        ORIGIN.to_owned(),
        Arc::new(ManualClock::new(now()).holding_every_sleep()),
        Duration::from_secs(5),
        Duration::from_secs(10),
    );

    assert_eq!(mail.drain().await.unwrap(), 1);

    let message_id = sender.message_ids.lock().unwrap()[0].clone();
    let message = mailpit
        .find_by_message_id(&message_id, Duration::from_secs(10))
        .await;
    let prefix = format!("{ORIGIN}/privacy/confirmation/confirm#token=");
    let token = message
        .text
        .split_whitespace()
        .find_map(|word| word.strip_prefix(&prefix))
        .expect("the text body holds the confirmation link");
    let token = LinkToken::parse(token).unwrap();
    let proof = EmailProof::Confirmation(
        session::redeem(&fixture.pool, &token, &fixture.clock)
            .await
            .unwrap(),
    );
    assert_eq!(fixture.count("candidate_documents").await, 0);
    fixture.confirm(&proof, submission).await.unwrap();
}
