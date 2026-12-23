//! The start of a screening session against PostgreSQL (async screening spec §7.5): one
//! transaction writes the session, the opening, and its delivery, or nothing.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use ats_core::candidates::identity::DigestKeys;
use ats_core::db::{self, DbError};
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::messaging::ChannelKind;
use ats_core::messaging::hash_key::HashKey;
use ats_core::messaging::routing::{CallerScope, Unavailable};
use ats_core::messaging::start::{Services, Start, StartError, Started, start};
use ats_core::queue::{MessageDeliveryInput, MessageDeliveryQueue};
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::{self, TestDatabase, pipeline::insert_application, tenant_tx};
use base64::Engine as _;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

const PHONE: &str = "+15551230000";

#[derive(Default)]
struct RecordingQueue {
    fail: bool,
    enqueued: Mutex<Vec<MessageDeliveryInput>>,
}

impl MessageDeliveryQueue for RecordingQueue {
    fn enqueue<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        input: &'a MessageDeliveryInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            if self.fail {
                return Err(DbError::Query("the queue is down".into()));
            }
            self.enqueued.lock().unwrap().push(*input);
            Ok(())
        })
    }
}

struct Fixture {
    _database: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
    hash_key: HashKey,
    digest_keys: DigestKeys,
}

impl Fixture {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, unit) = testing::create_organization(&pool, "screening-start").await;
        let encoded = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        let hash_key = HashKey::from_lookup(&|_| Some(encoded.clone()))
            .unwrap()
            .unwrap();
        let digest_keys = DigestKeys::load_with(&pool, |_| Some(encoded.clone()))
            .await
            .unwrap();
        Self {
            _database: database,
            pool,
            org,
            unit,
            user: UserId::new(),
            hash_key,
            digest_keys,
        }
    }

    /// A transaction that row-level security binds to the organization.
    async fn begin(&self) -> Transaction<'static, Postgres> {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    async fn run(&self, sql: &str) {
        let mut tx = self.begin().await;
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn count(&self, sql: &str) -> i64 {
        let mut tx = self.begin().await;
        sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap()
    }

    async fn text(&self, sql: &str) -> String {
        let mut tx = self.begin().await;
        sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap()
    }

    /// An application to a US job with screening questions, of a candidate with `PHONE`.
    async fn application(&self, email: &str) -> Uuid {
        let at = "2026-01-01T09:00:00Z".parse().unwrap();
        let candidate = testing::insert_candidate(
            &self.pool,
            self.org,
            self.unit,
            self.user,
            "Candidate",
            email,
            at,
        )
        .await;
        self.run(&format!(
            "UPDATE candidates SET phone = '{PHONE}',
                 phone_digest = sha256(convert_to(id::text, 'UTF8')) WHERE id = '{}'",
            candidate.as_uuid()
        ))
        .await;
        let application =
            insert_application(&self.pool, self.org, self.unit, candidate, self.user, at).await;
        application.application_id
    }

    async fn questions(&self, application: Uuid) {
        self.run(&format!(
            "INSERT INTO screening_question_sets
                 (id, organization_id, business_unit_id, job_id, questions, created_at, updated_at)
             SELECT gen_random_uuid(), organization_id, business_unit_id, job_id,
                 jsonb_build_array(jsonb_build_object('id', gen_random_uuid(), 'text', 'Why?',
                     'criteria', jsonb_build_array(
                         jsonb_build_object('id', gen_random_uuid(), 'text', 'A reason')))),
                 now(), now()
             FROM applications WHERE id = '{application}'"
        ))
        .await;
    }

    async fn sms_account(&self) {
        self.run(&format!(
            "INSERT INTO messaging_channel_accounts
                (id, organization_id, kind, adapter, display_name, sender_id,
                 provider_account_id, access_secret, created_at, updated_at)
             VALUES (gen_random_uuid(), '{}', 'sms', 'twilio', 'SMS', '+15550000000', 'AC1',
                 decode(repeat('ab', 40), 'hex'), now(), now())",
            self.org.as_uuid()
        ))
        .await;
    }

    /// Starts in one transaction, committed only on success.
    async fn start(
        &self,
        queue: &RecordingQueue,
        application: Uuid,
        channel: ChannelKind,
        attested: bool,
    ) -> Result<Started, StartError> {
        let services = Services {
            hash_key: &self.hash_key,
            digest_keys: &self.digest_keys,
            queue,
        };
        let mut tx = tenant_tx(&self.pool, self.org).await;
        let started = start(
            &mut tx,
            &services,
            self.unit,
            Start {
                application,
                channel: Some(channel),
                contact_attestation: attested,
                started_by: CreatedBy::User(self.user),
                scope: CallerScope::Organization,
                email_configured: true,
                trace_id: None,
                at: "2026-02-01T09:00:00Z".parse().unwrap(),
            },
        )
        .await?;
        tx.commit().await.unwrap();
        Ok(started)
    }

    async fn rows_written(&self) -> i64 {
        self.count(
            "SELECT (SELECT count(*) FROM messaging_sessions)
                 + (SELECT count(*) FROM messaging_messages)
                 + (SELECT count(*) FROM audit_logs WHERE action = 'screening.started')",
        )
        .await
    }
}

#[tokio::test]
async fn an_email_start_writes_the_session_the_opening_and_its_delivery() {
    let fixture = Fixture::new().await;
    let application = fixture.application("a@example.test").await;
    fixture.questions(application).await;
    let queue = RecordingQueue::default();

    let started = fixture
        .start(&queue, application, ChannelKind::Email, false)
        .await
        .unwrap();

    assert_eq!(
        *queue.enqueued.lock().unwrap(),
        [MessageDeliveryInput {
            organization_id: fixture.org.as_uuid(),
            message_id: started.opening,
        }]
    );
    assert_eq!(
        fixture
            .text("SELECT status || ' ' || turn || ' ' || ai_review FROM messaging_sessions")
            .await,
        "initiated 1 pending"
    );
    let body = fixture.text("SELECT body FROM messaging_messages").await;
    assert!(body.contains("{link}"), "the link is derived at send time");
    assert!(body.contains("1 short questions"));
    assert_eq!(
        fixture
            .count("SELECT jsonb_array_length(notice_snapshot)::bigint FROM messaging_sessions")
            .await,
        3
    );
    assert_eq!(
        fixture
            .count(
                "SELECT count(*) FROM messaging_messages
                 WHERE role = 'opening' AND delivery_status = 'pending' AND proof_issue_seq IS NULL"
            )
            .await,
        1
    );
    assert_eq!(fixture.rows_written().await, 3);

    let again = fixture
        .start(&queue, application, ChannelKind::Email, false)
        .await;
    assert!(matches!(again, Err(StartError::AlreadyActive)));
}

#[tokio::test]
async fn a_phone_start_needs_the_attestation_and_draws_the_proof_order() {
    let fixture = Fixture::new().await;
    fixture.sms_account().await;
    let application = fixture.application("a@example.test").await;
    fixture.questions(application).await;
    let queue = RecordingQueue::default();

    let refused = fixture
        .start(&queue, application, ChannelKind::Sms, false)
        .await;
    assert!(matches!(refused, Err(StartError::AttestationRequired)));
    assert_eq!(fixture.rows_written().await, 0);

    fixture
        .start(&queue, application, ChannelKind::Sms, true)
        .await
        .unwrap();
    assert_eq!(
        fixture
            .count("SELECT count(*) FROM messaging_messages WHERE proof_issue_seq IS NOT NULL")
            .await,
        1
    );
    for table in [
        "messaging_sessions WHERE contact_permission",
        "audit_logs WHERE action = 'screening.started' AND details -> 'contact_permission'",
    ] {
        let basis = fixture
            .count(&format!(
                "SELECT count(*) FROM {table} ->> 'basis' = 'staff_attestation'"
            ))
            .await;
        assert_eq!(basis, 1, "{table}");
    }

    // The number moves to another candidate while the first session is still open on it.
    fixture
        .run("UPDATE candidates SET phone = NULL, phone_digest = NULL")
        .await;
    let other = fixture.application("b@example.test").await;
    fixture.questions(other).await;
    let busy = fixture.start(&queue, other, ChannelKind::Sms, true).await;
    assert!(matches!(
        busy,
        Err(StartError::ChannelUnavailable(reasons))
            if reasons == [(ChannelKind::Sms, Unavailable::AddressBusy)]
    ));
}

#[tokio::test]
async fn a_start_that_cannot_enqueue_leaves_nothing() {
    let fixture = Fixture::new().await;
    let application = fixture.application("a@example.test").await;
    fixture.questions(application).await;
    let queue = RecordingQueue {
        fail: true,
        ..RecordingQueue::default()
    };

    let failed = fixture
        .start(&queue, application, ChannelKind::Email, false)
        .await;

    assert!(matches!(failed, Err(StartError::Db(_))));
    assert_eq!(fixture.rows_written().await, 0);
}

#[tokio::test]
async fn a_job_without_questions_is_not_configured() {
    let fixture = Fixture::new().await;
    let application = fixture.application("a@example.test").await;

    let refused = fixture
        .start(
            &RecordingQueue::default(),
            application,
            ChannelKind::Email,
            false,
        )
        .await;

    assert!(matches!(refused, Err(StartError::NotConfigured)));
    assert_eq!(fixture.rows_written().await, 0);
}
