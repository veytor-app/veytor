//! A database with one organization, an application with screening questions, and recording
//! queues, for the screening session tests.
// Each test binary uses a part of it.
#![allow(dead_code)]

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use ats_core::candidates::identity::DigestKeys;
use ats_core::db::{self, DbError};
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::messaging::ChannelKind;
use ats_core::messaging::accounts::encrypt_secret;
use ats_core::messaging::hash_key::HashKey;
use ats_core::messaging::routing::CallerScope;
use ats_core::messaging::start::{Services, Start, StartError, Started, start};
use ats_core::messaging::tokens::PageTokenKey;
use ats_core::queue::{
    MessageDeliveryInput, MessageDeliveryQueue, ScreeningTurnInput, ScreeningTurnQueue,
};
use ats_core::repo::candidates::CreatedBy;
use ats_core::secret::Secret;
use ats_core::secrets::SecretKeys;
use ats_core::testing::{self, TestDatabase, pipeline::insert_application, tenant_tx};
use base64::Engine as _;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

pub const PHONE: &str = "+15551230000";

pub fn secret_keys() -> SecretKeys {
    let key = base64::engine::general_purpose::STANDARD.encode([9u8; 32]);
    SecretKeys::parse(&Secret::new(format!("1:{key}"))).unwrap()
}

#[derive(Default)]
pub struct RecordingQueue {
    pub fail: bool,
    pub enqueued: Mutex<Vec<MessageDeliveryInput>>,
    /// The messages that still have a task.
    pub live: Mutex<Vec<Uuid>>,
}

impl MessageDeliveryQueue for RecordingQueue {
    fn is_live<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        input: &'a MessageDeliveryInput,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>> {
        Box::pin(async move { Ok(self.live.lock().unwrap().contains(&input.message_id)) })
    }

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

pub struct Fixture {
    _database: TestDatabase,
    pub pool: PgPool,
    pub org: OrganizationId,
    pub unit: BusinessUnitId,
    pub user: UserId,
    pub hash_key: HashKey,
    pub digest_keys: DigestKeys,
    pub page_key: PageTokenKey,
    pub secret_keys: SecretKeys,
}

impl Fixture {
    pub async fn new() -> Self {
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
        let page_key = PageTokenKey::from_lookup(&|_| Some(encoded.clone()))
            .unwrap()
            .unwrap();
        Self {
            page_key,
            secret_keys: secret_keys(),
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
    pub async fn begin(&self) -> Transaction<'static, Postgres> {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    pub async fn run(&self, sql: &str) {
        let mut tx = self.begin().await;
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    pub async fn count(&self, sql: &str) -> i64 {
        let mut tx = self.begin().await;
        sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap()
    }

    pub async fn text(&self, sql: &str) -> String {
        let mut tx = self.begin().await;
        sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap()
    }

    /// An application to a US job with screening questions, of a candidate with `PHONE`.
    pub async fn application(&self, email: &str) -> Uuid {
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

    pub async fn questions(&self, application: Uuid) {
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

    /// Questions for the job of `application`, unless it has them.
    pub async fn questions_once(&self, application: Uuid) {
        let has = self
            .count(&format!(
                "SELECT count(*) FROM screening_question_sets s JOIN applications a
                     ON a.job_id = s.job_id WHERE a.id = '{application}'"
            ))
            .await;
        if has == 0 {
            self.questions(application).await;
        }
    }

    pub async fn uuid(&self, sql: &str) -> Uuid {
        let mut tx = self.begin().await;
        sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap()
    }

    fn sealed(&self, column: &'static str) -> String {
        let value = Secret::new("provider-secret".to_owned());
        hex::encode(encrypt_secret(Some(&self.secret_keys), self.org, column, &value).unwrap())
    }

    pub async fn whatsapp_account(&self) {
        self.whatsapp_account_of("100", "200", "ef").await;
    }

    /// A WhatsApp account with the number `sender`, the business account `business`, and an app
    /// secret whose digest is the byte `digest`.
    pub async fn whatsapp_account_of(&self, sender: &str, business: &str, digest: &str) {
        let languages = r#""languages": {"en-US": "en_US", "pt-BR": "pt_BR"}"#;
        self.run(&format!(
            "INSERT INTO messaging_channel_accounts
                (id, organization_id, kind, adapter, display_name, sender_id,
                 provider_account_id, access_secret, webhook_secret, webhook_secret_digest,
                 verify_token, templates, created_at, updated_at)
             VALUES (gen_random_uuid(), '{}', 'whatsapp', 'whatsapp_cloud', 'WhatsApp', '{sender}',
                 '{business}', decode('{}', 'hex'), decode('{}', 'hex'),
                 decode(repeat('{digest}', 32), 'hex'), decode(repeat('12', 40), 'hex'),
                 '{{\"opening\": {{\"name\": \"opening\", {languages}}},
                    \"resume\": {{\"name\": \"resume\", {languages}}}}}'::jsonb,
                 now(), now())",
            self.org.as_uuid(),
            self.sealed("access_secret"),
            self.sealed("webhook_secret"),
        ))
        .await;
    }

    pub async fn sms_account(&self) {
        self.run(&format!(
            "INSERT INTO messaging_channel_accounts
                (id, organization_id, kind, adapter, display_name, sender_id,
                 provider_account_id, access_secret, created_at, updated_at)
             VALUES (gen_random_uuid(), '{}', 'sms', 'twilio', 'SMS', '+15550000000', 'AC1',
                 decode('{}', 'hex'), now(), now())",
            self.org.as_uuid(),
            self.sealed("access_secret"),
        ))
        .await;
    }

    /// Starts in one transaction, committed only on success.
    pub async fn start(
        &self,
        queue: &dyn MessageDeliveryQueue,
        application: Uuid,
        channel: ChannelKind,
        attested: bool,
    ) -> Result<Started, StartError> {
        let services = Services {
            hash_key: Some(&self.hash_key),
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
                served: ChannelKind::ALL.to_vec(),
                trace_id: None,
                at: "2026-02-01T09:00:00Z".parse().unwrap(),
            },
        )
        .await?;
        tx.commit().await.unwrap();
        Ok(started)
    }

    pub async fn rows_written(&self) -> i64 {
        self.count(
            "SELECT (SELECT count(*) FROM messaging_sessions)
                 + (SELECT count(*) FROM messaging_messages)
                 + (SELECT count(*) FROM audit_logs WHERE action = 'screening.started')",
        )
        .await
    }
}

#[derive(Default)]
pub struct RecordingTurns {
    pub enqueued: Mutex<Vec<ScreeningTurnInput>>,
}

impl ScreeningTurnQueue for RecordingTurns {
    fn enqueue<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        input: &'a ScreeningTurnInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.enqueued.lock().unwrap().push(*input);
            Ok(())
        })
    }
}
