//! Confirming a submission through its email link (career-site-and-fast-apply §§7.6, 7.8).

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::auth::link_token::LinkToken;
use ats_core::candidates::identity::DigestKeys;
use ats_core::country_packs::CountryCode;
use ats_core::country_packs::privacy::{NoticeKind, NoticeLocale, Purpose};
use ats_core::db;
use ats_core::fast_apply::confirmation::{ConfirmError, Confirmation, Confirming, ConsentResult};
use ats_core::fast_apply::intake::{self, NewSubmission};
use ats_core::fast_apply::session::{self, EmailProof};
use ats_core::fast_apply::{
    ContactKeyKind, DocumentContentKind, PendingConsent, ShownPrivacyNotice, SubmissionSource,
    SubmissionUpload, SubmittedContact,
};
use ats_core::ids::{ApplicationSubmissionId, BusinessUnitId, JobId, OrganizationId, UserId};
use ats_core::jobs::{DisqualifyingAnswer, KnockoutQuestion};
use ats_core::testing::{self, TestDatabase, pipeline::insert_application};
use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

const AT: &str = "2026-01-01T09:00:00Z";
const ORIGIN: &str = "https://ats.example.test";
const EMAIL: &str = "new@example.test";

struct Fixture {
    database: TestDatabase,
    pool: PgPool,
    keys: DigestKeys,
    org: OrganizationId,
    unit: BusinessUnitId,
    job: JobId,
    clock: ManualClock,
    queue: testing::pipeline::TestStageEntryQueue,
}

fn now() -> Timestamp {
    AT.parse().unwrap()
}

async fn fixture() -> Fixture {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "confirmation").await;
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
    let job = insert_application(&pool, org, unit, candidate, actor, now())
        .await
        .job_id;
    let queue = testing::pipeline::stage_entry_queue(&pool).await;
    let fixture = Fixture {
        database,
        pool,
        keys: DigestKeys::parse_for_tests("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=").unwrap(),
        org,
        unit,
        job: JobId::from_uuid(job),
        clock: ManualClock::new(now()),
        queue,
    };
    fixture
        .run(&format!(
            "UPDATE jobs SET status = 'open', opened_at = now() WHERE id = '{job}'"
        ))
        .await;
    fixture
}

impl Fixture {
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
        let digest = self.keys.proof_key_digest(
            self.org,
            ats_core::candidates::identity::ProofKind::Email,
            email,
        );
        let new = NewSubmission {
            id,
            business_unit_id: self.unit,
            job_id: self.job,
            orphan_id: orphan,
            reference: "ABCD1234".to_owned(),
            contact_key_kind: ContactKeyKind::Email,
            contact_key_digest: digest.to_array(),
            submitted_contact: SubmittedContact {
                full_name: name.to_owned(),
                email: Some(email.to_owned()),
                phone: None,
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
            confirmation_token_sha256: None,
            challenge_token: None,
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
            source: SubmissionSource::CareerSite,
            source_detail: None,
            pending_consents: pending,
        };
        let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
        intake::store(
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
        id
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

    async fn confirm(
        &self,
        proof: &EmailProof,
        submission: ApplicationSubmissionId,
    ) -> Result<Confirmation, ConfirmError> {
        Confirming {
            pool: &self.pool,
            keys: &self.keys,
            queue: &self.queue,
            clock: &self.clock,
            trace_id: None,
        }
        .by_email(proof, submission)
        .await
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
    assert_eq!(fixture.count("applications").await, applications + 1);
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
