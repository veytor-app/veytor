//! The intake transaction of a public application (career-site-and-fast-apply §7.6, step 4).

use ats_core::spam::network::NetworkKey;
use sha2::{Digest, Sha256};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::auth::link_token::LinkToken;
use ats_core::candidates::identity::DigestKeys;
use ats_core::country_packs::privacy::NoticeLocale;
use ats_core::db;
use ats_core::email::{EmailError, RecordingEmailSender};
use ats_core::fast_apply::codes::{self, SubmissionContacts};
use ats_core::fast_apply::delivery::ConfirmationMail;
use ats_core::fast_apply::intake::{self, IntakeError, NewSubmission, Outcome};
use ats_core::fast_apply::{
    ContactKeyKind, DocumentContentKind, ShownPrivacyNotice, SubmissionSource, SubmissionUpload,
    SubmittedContact,
};
use ats_core::identity::delivery::SubmissionDirectory;
use ats_core::ids::{ApplicationSubmissionId, BusinessUnitId, JobId, OrganizationId, UserId};
use ats_core::jobs::{DisqualifyingAnswer, KnockoutQuestion};
use ats_core::testing::{self, TestDatabase, pipeline::insert_application};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

const AT: &str = "2026-01-01T09:00:00Z";
const ORIGIN: &str = "https://ats.example.test";
const QUESTION: Uuid = Uuid::from_u128(7);

struct Fixture {
    _database: TestDatabase,
    pool: PgPool,
    keys: DigestKeys,
    org: OrganizationId,
    unit: BusinessUnitId,
    job: JobId,
}

fn now() -> Timestamp {
    AT.parse().unwrap()
}

fn questions() -> Vec<KnockoutQuestion> {
    vec![KnockoutQuestion {
        id: QUESTION,
        question: "Can you work nights?".to_owned(),
        disqualifying_answer: DisqualifyingAnswer::No,
    }]
}

async fn fixture() -> Fixture {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "intake").await;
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
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE jobs SET status = 'open', opened_at = now(), knockout_questions = $2::jsonb
         WHERE id = $1",
    )
    .bind(job)
    .bind(serde_json::to_string(&questions()).unwrap())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    Fixture {
        _database: database,
        pool,
        keys: DigestKeys::parse_for_tests("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=").unwrap(),
        org,
        unit,
        job: JobId::from_uuid(job),
    }
}

impl Fixture {
    /// The orphan row the upload step commits before the object write.
    async fn orphan(&self) -> (Uuid, String) {
        let id = Uuid::new_v4();
        let key = format!("orgs/{}/resumes/{id}", self.org.as_uuid());
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO upload_orphans (id, organization_id, business_unit_id, object_key,
                 created_at) VALUES ($1, $2, $3, $4, now())",
        )
        .bind(id)
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(&key)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        (id, key)
    }

    async fn submission(&self, digest: u8) -> NewSubmission {
        let (orphan_id, object_key) = self.orphan().await;
        NewSubmission {
            id: ApplicationSubmissionId::from_uuid(Uuid::new_v4()),
            business_unit_id: self.unit,
            job_id: Some(self.job),
            orphan_id,
            reference: "ABCD1234".to_owned(),
            contact_key_kind: ContactKeyKind::Email,
            contact_key_digest: [digest; 32],
            submitted_contact: SubmittedContact {
                full_name: "New Person".to_owned(),
                email: Some("new@example.test".to_owned()),
                phone: None,
                linkedin_url: None,
                country_code: None,
            },
            tax_id: None,
            upload: SubmissionUpload {
                object_key,
                content_kind: DocumentContentKind::Pdf,
                size_bytes: 10,
                sha256: "0".repeat(64),
                file_name: None,
            },
            confirmation_token_sha256: None,
            challenge_token: None,
            form_revision: self.keys.form_revision(self.org, &questions()),
            answers: vec![(QUESTION, DisqualifyingAnswer::No)],
            privacy_notice: ShownPrivacyNotice {
                pack: "generic".to_owned(),
                version: 1,
                locale: NoticeLocale::EnUs,
                sha256: "0".repeat(64),
            },
            source: SubmissionSource::CareerSite,
            source_detail: None,
            referral_code: None,
            pending_consents: Vec::new(),
        }
    }

    async fn store(
        &self,
        new: &NewSubmission,
        ip: u8,
        at: Timestamp,
    ) -> Result<Outcome, IntakeError> {
        let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, ip));
        intake::store(&self.pool, &self.keys, self.org, new, ip, ORIGIN, at).await
    }

    async fn count(&self, sql: &str) -> i64 {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap()
    }

    async fn submissions(&self) -> i64 {
        self.count("SELECT count(*) FROM application_submissions")
            .await
    }

    async fn orphans(&self) -> i64 {
        self.count("SELECT count(*) FROM upload_orphans").await
    }

    async fn discarded(&self) -> i64 {
        self.count("SELECT count(*) FROM object_deletions WHERE erasure_request_id IS NULL")
            .await
    }

    async fn limit_drops(&self) -> i64 {
        self.count(
            "SELECT COALESCE(sum(dropped_count), 0)::bigint FROM job_intake_drops
             WHERE reason = 'limit'",
        )
        .await
    }
}

#[tokio::test]
async fn a_stored_submission_takes_the_upload_and_touches_no_candidate_record() {
    let f = fixture().await;
    let candidates = f.count("SELECT count(*) FROM candidates").await;
    let applications = f.count("SELECT count(*) FROM applications").await;
    let new = f.submission(1).await;

    assert_eq!(
        f.store(&new, 1, now()).await.unwrap(),
        Outcome::Stored { code: None }
    );

    assert_eq!(f.submissions().await, 1);
    assert_eq!(f.orphans().await, 0);
    assert_eq!(f.discarded().await, 0);
    assert_eq!(
        f.count("SELECT count(*) FROM application_submissions WHERE NOT knockout_flagged AND knockout_answers @> '[{\"disqualifying\": true}]'").await,
        0
    );
    assert_eq!(
        f.count("SELECT count(*) FROM application_submissions WHERE knockout_flagged")
            .await,
        1
    );
    assert_eq!(f.count("SELECT count(*) FROM candidates").await, candidates);
    assert_eq!(
        f.count("SELECT count(*) FROM applications").await,
        applications
    );
}

#[tokio::test]
async fn a_stale_form_revision_stores_nothing_and_discards_the_upload() {
    let f = fixture().await;
    let mut new = f.submission(1).await;
    new.form_revision = "0".repeat(64);

    assert!(matches!(
        f.store(&new, 1, now()).await,
        Err(IntakeError::FormChanged)
    ));

    assert_eq!(f.submissions().await, 0);
    assert_eq!(f.orphans().await, 0);
    assert_eq!(f.discarded().await, 1);
}

#[tokio::test]
async fn a_job_that_is_not_open_is_not_found() {
    let f = fixture().await;
    let new = f.submission(1).await;
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE jobs SET status = 'closed', closed_at = now()")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert!(matches!(
        f.store(&new, 1, now()).await,
        Err(IntakeError::NotFound)
    ));
    assert_eq!(f.submissions().await, 0);
    assert_eq!(f.discarded().await, 1);
}

#[tokio::test]
async fn an_upload_whose_orphan_row_is_gone_is_never_referenced() {
    let f = fixture().await;
    let mut new = f.submission(1).await;
    new.orphan_id = Uuid::new_v4();

    assert!(matches!(
        f.store(&new, 1, now()).await,
        Err(IntakeError::UploadLost)
    ));
    assert_eq!(f.submissions().await, 0);
    assert_eq!(f.discarded().await, 0);
}

#[tokio::test]
async fn five_an_hour_from_one_ip_and_twenty_from_all_are_stored_per_contact_key() {
    let f = fixture().await;
    for _ in 0..5 {
        let new = f.submission(1).await;
        assert_eq!(
            f.store(&new, 1, now()).await.unwrap(),
            Outcome::Stored { code: None }
        );
    }
    let sixth = f.submission(1).await;
    assert_eq!(f.store(&sixth, 1, now()).await.unwrap(), Outcome::Dropped);
    assert_eq!(f.limit_drops().await, 1);
    assert_eq!(f.discarded().await, 1);

    // Another IP, and another key from the first IP, are not held back.
    for (digest, ip) in [(1, 2), (2, 1)] {
        let new = f.submission(digest).await;
        assert_eq!(
            f.store(&new, ip, now()).await.unwrap(),
            Outcome::Stored { code: None }
        );
    }

    // 6 are stored under the first key; the drop did not count. 14 more reach the ceiling.
    for (ip, stored) in [(2, 4), (3, 5), (4, 5)] {
        for _ in 0..stored {
            let new = f.submission(1).await;
            assert_eq!(
                f.store(&new, ip, now()).await.unwrap(),
                Outcome::Stored { code: None }
            );
        }
    }
    let over = f.submission(1).await;
    assert_eq!(f.store(&over, 9, now()).await.unwrap(), Outcome::Dropped);

    let later = now() + SignedDuration::from_hours(1);
    let next = f.submission(1).await;
    assert_eq!(
        f.store(&next, 9, later).await.unwrap(),
        Outcome::Stored { code: None }
    );
}

const QUEUED: &str = "SELECT count(*) FROM confirmation_email_outbox o
    JOIN portal_links l ON l.organization_id = o.organization_id AND l.id = o.portal_link_id
        AND l.application_submission_id = o.application_submission_id
    WHERE l.kind = 'application_confirmation' AND l.candidate_id IS NULL";

#[tokio::test]
async fn an_address_gets_three_confirmation_emails_a_day_and_later_submissions_are_stored() {
    let f = fixture().await;
    for _ in 0..4 {
        let new = f.submission(1).await;
        assert_eq!(
            f.store(&new, 1, now()).await.unwrap(),
            Outcome::Stored { code: None }
        );
    }
    assert_eq!((f.submissions().await, f.count(QUEUED).await), (4, 3));

    let next_day = now() + SignedDuration::from_hours(24);
    let new = f.submission(1).await;
    f.store(&new, 1, next_day).await.unwrap();
    assert_eq!(f.count(QUEUED).await, 4);
}

#[tokio::test]
async fn at_the_daily_ceiling_nothing_is_queued_and_the_day_is_audited_once() {
    let f = fixture().await;
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO confirmation_email_days (organization_id, day, sent)
         VALUES ($1, '2026-01-01', 1000)",
    )
    .bind(f.org.as_uuid())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    for digest in [1, 2] {
        let new = f.submission(digest).await;
        assert_eq!(
            f.store(&new, 1, now()).await.unwrap(),
            Outcome::Stored { code: None }
        );
    }
    assert_eq!(f.count(QUEUED).await, 0);
    // A refusal at the ceiling does not use up the address's allowance.
    assert_eq!(
        f.count("SELECT count(*) FROM confirmation_email_windows")
            .await,
        0
    );
    assert_eq!(
        f.count(
            "SELECT count(*) FROM audit_logs WHERE action = 'confirmation_email.ceiling_reached'"
        )
        .await,
        1
    );
}

const TOKEN: &str = "confirmation-token-of-the-applicant";
const PHONE: &str = "+5511987654321";
const OPEN_CHALLENGES: &str = "SELECT count(*) FROM identity_challenges
     WHERE purpose = 'submission_confirm' AND used_at IS NULL";

impl Fixture {
    async fn phone_submission(&self) -> NewSubmission {
        let mut new = self.submission(3).await;
        new.contact_key_kind = ContactKeyKind::Phone;
        new.submitted_contact.email = None;
        new.submitted_contact.phone = Some(PHONE.to_owned());
        new.confirmation_token_sha256 = Some(codes::confirmation_token_hash(TOKEN));
        new.challenge_token = Some(LinkToken::generate());
        new
    }

    async fn resend(&self, token: &str, at: Timestamp) -> Option<Uuid> {
        codes::resend(&self.pool, self.org, token, at)
            .await
            .unwrap()
            .challenge_id()
    }
}

#[tokio::test]
async fn a_phone_submission_requests_a_code_that_names_it() {
    let fixture = fixture().await;
    let new = fixture.phone_submission().await;
    let outcome = fixture.store(&new, 1, now()).await.unwrap();
    assert!(matches!(outcome, Outcome::Stored { code: Some(_) }));
    assert_eq!(fixture.count(OPEN_CHALLENGES).await, 1);

    let directory = SubmissionContacts::new(fixture.pool.clone());
    let contact = directory.contact(new.id.as_uuid()).await.unwrap().unwrap();
    assert_eq!(contact.phone, PHONE);
    assert_eq!(contact.business_unit_id, fixture.unit);
    assert!(directory.contact(Uuid::new_v4()).await.unwrap().is_none());
}

#[tokio::test]
async fn a_new_code_retires_the_earlier_one_and_a_throttled_request_keeps_it() {
    let fixture = fixture().await;
    let new = fixture.phone_submission().await;
    fixture.store(&new, 1, now()).await.unwrap();

    let second = fixture.resend(TOKEN, now()).await;
    assert!(second.is_some());
    assert_eq!(fixture.count(OPEN_CHALLENGES).await, 1);

    // The number's issue bucket holds two tokens.
    assert_eq!(fixture.resend(TOKEN, now()).await, None);
    assert_eq!(fixture.count(OPEN_CHALLENGES).await, 1);
}

#[tokio::test]
async fn a_new_code_for_an_unknown_or_expired_submission_stores_nothing() {
    let fixture = fixture().await;
    let new = fixture.phone_submission().await;
    fixture.store(&new, 1, now()).await.unwrap();
    let later = now() + SignedDuration::from_hours(48);

    assert_eq!(fixture.resend("another-token", now()).await, None);
    assert_eq!(fixture.resend(TOKEN, later).await, None);
    assert_eq!(
        fixture
            .count("SELECT count(*) FROM identity_challenges")
            .await,
        1
    );
}

impl Fixture {
    fn mail(&self, sender: Arc<RecordingEmailSender>, at: Timestamp) -> ConfirmationMail {
        ConfirmationMail::new(
            self.pool.clone(),
            self.keys.clone(),
            sender,
            ORIGIN.to_owned(),
            Arc::new(ManualClock::new(at)),
            Duration::from_secs(5),
            Duration::from_secs(5),
        )
    }
}

#[tokio::test]
async fn a_queued_confirmation_email_is_sent_once_with_the_link_of_its_submission() {
    let f = fixture().await;
    let new = f.submission(1).await;
    f.store(&new, 1, now()).await.unwrap();
    let sender = Arc::new(RecordingEmailSender::new());
    let mail = f.mail(sender.clone(), now());

    assert_eq!(mail.drain().await.unwrap(), 1);
    assert_eq!(mail.drain().await.unwrap(), 0);

    let sent = sender.sent();
    assert_eq!(sent.len(), 1);
    let body = sent[0].email.text_body();
    assert!(body.contains("ABCD-1234"), "{body}");
    let token = body.split("#token=").nth(1).unwrap();
    let token = LinkToken::parse(token.split_whitespace().next().unwrap()).unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let stored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM portal_links WHERE token_sha256 = $1")
            .bind(&token.hash()[..])
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(stored, 1);
    drop(tx);
    assert_eq!(
        f.count("SELECT count(*) FROM confirmation_email_outbox")
            .await,
        0
    );
}

#[tokio::test]
async fn an_uncertain_attempt_is_not_retried() {
    let f = fixture().await;
    let new = f.submission(1).await;
    f.store(&new, 1, now()).await.unwrap();
    let sender = Arc::new(RecordingEmailSender::new());
    sender.fail_next(EmailError::Unavailable);
    let mail = f.mail(sender.clone(), now());

    assert_eq!(mail.drain().await.unwrap(), 1);
    assert_eq!(mail.drain().await.unwrap(), 0);
    assert!(sender.sent().is_empty());
    assert_eq!(
        f.count("SELECT count(*) FROM confirmation_email_outbox")
            .await,
        0
    );
}

#[tokio::test]
async fn an_expired_link_retires_the_email_without_a_provider_call() {
    let f = fixture().await;
    let new = f.submission(1).await;
    f.store(&new, 1, now()).await.unwrap();
    let sender = Arc::new(RecordingEmailSender::new());
    let late = now() + SignedDuration::from_hours(48);

    assert_eq!(f.mail(sender.clone(), late).drain().await.unwrap(), 1);
    assert!(sender.sent().is_empty());
    assert_eq!(
        f.count("SELECT count(*) FROM confirmation_email_outbox")
            .await,
        0
    );
}

/// Analytics and spam spec §8.3: the submission gets one mark, and neither its address, its
/// prefix, nor an unkeyed digest of either is left in any table, the job payloads included.
#[tokio::test]
async fn a_submission_leaves_a_keyed_mark_and_no_trace_of_its_address() {
    let f = fixture().await;
    let key = NetworkKey::parse(ats_core::testing::TEST_SPAM_NETWORK_KEY).unwrap();
    let new = f.submission(1).await;
    let ip: IpAddr = "203.0.113.77".parse().unwrap();
    let sender = intake::Sender {
        ip,
        network: Some(&key),
    };
    intake::store(&f.pool, &f.keys, f.org, &new, sender, ORIGIN, now())
        .await
        .unwrap();
    assert_eq!(
        f.count("SELECT count(*) FROM intake_network_marks").await,
        1
    );

    let text = async |sql: &str| {
        ats_core::testing::system_scalar(&f.pool, sql)
            .await
            .unwrap()
    };
    let tables = text(
        "SELECT string_agg(format('%I.%I', table_schema, table_name), ',')
         FROM information_schema.tables
         WHERE table_schema IN ('public', 'underway') AND table_type = 'BASE TABLE'",
    )
    .await;
    let mut stored = String::new();
    for table in tables.split(',') {
        let sql = format!("SELECT COALESCE(string_agg(t::text, ' '), '') FROM {table} t");
        stored.push_str(&text(&sql).await);
    }
    assert!(
        stored.contains(&new.id.as_uuid().to_string()),
        "it reads the rows"
    );
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    for secret in ["203.0.113.77", "203.0.113"] {
        assert!(!stored.contains(secret), "{secret}");
        assert!(!stored.contains(&hex(secret.as_bytes())), "{secret}");
        assert!(!stored.contains(&hex(&Sha256::digest(secret))), "{secret}");
    }
    for octets in [&[203, 0, 113, 77][..], &[203, 0, 113]] {
        assert!(!stored.contains(&hex(&Sha256::digest(octets))));
    }

    // A deleted submission takes its mark, on whichever path deletes it.
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    for table in [
        "confirmation_email_outbox",
        "portal_links",
        "application_submissions",
    ] {
        sqlx::query(&format!("DELETE FROM {table}"))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(
        f.count("SELECT count(*) FROM intake_network_marks").await,
        0
    );
}
