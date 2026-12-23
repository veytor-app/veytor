//! Routing of a screening session against PostgreSQL (async screening spec §7.2): the four checks
//! and what each caller may learn about them.

use std::collections::BTreeSet;

use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::messaging::ChannelKind;
use ats_core::messaging::hash_key::HashKey;
use ats_core::messaging::routing::{CallerScope, Unavailable, channels};
use ats_core::testing::{self, TestDatabase, pipeline::insert_application, tenant_tx};
use base64::Engine as _;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

const PHONE: &str = "+15551230000";

struct Fixture {
    _database: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
    key: HashKey,
}

impl Fixture {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, unit) = testing::create_organization(&pool, "screening-routing").await;
        let encoded = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        let key = HashKey::from_lookup(&|_| Some(encoded.clone()))
            .unwrap()
            .unwrap();
        Self {
            _database: database,
            pool,
            org,
            unit,
            user: UserId::new(),
            key,
        }
    }

    /// A candidate with `PHONE` and an email, with an application to a US job.
    async fn application(&self, unit: BusinessUnitId, email: &str) -> (CandidateId, Uuid) {
        let at = "2026-01-01T09:00:00Z".parse().unwrap();
        let candidate = testing::insert_candidate(
            &self.pool,
            self.org,
            unit,
            self.user,
            "Candidate",
            email,
            at,
        )
        .await;
        let mut tx = self.begin().await;
        sqlx::query(
            "UPDATE candidates SET phone = $1, phone_digest = sha256(convert_to(id::text, 'UTF8'))
             WHERE id = $2",
        )
        .bind(PHONE)
        .bind(candidate.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let application =
            insert_application(&self.pool, self.org, unit, candidate, self.user, at).await;
        (candidate, application.application_id)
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

    async fn other_unit(&self) -> BusinessUnitId {
        let unit = BusinessUnitId::new();
        let mut tx = self.begin().await;
        sqlx::query(
            "INSERT INTO business_units (id, organization_id, name, country_code, currency_code,
             distance_unit, created_at)
         VALUES ($1, $2, 'Other', 'US', 'USD', 'mi', now())",
        )
        .bind(unit.as_uuid())
        .bind(self.org.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        unit
    }

    async fn sms_account(&self) -> Uuid {
        let id = Uuid::new_v4();
        let mut tx = self.begin().await;
        sqlx::query(
            "INSERT INTO messaging_channel_accounts
                (id, organization_id, kind, adapter, display_name, sender_id,
                 provider_account_id, access_secret, created_at, updated_at)
             VALUES ($1, $2, 'sms', 'twilio', 'SMS', '+15550000000', 'AC1',
                 decode(repeat('ab', 40), 'hex'), now(), now())",
        )
        .bind(id)
        .bind(self.org.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        id
    }

    async fn open_session(&self, application: Uuid, account: Uuid) {
        let hash = self.key.address_digest(self.org, ChannelKind::Sms, PHONE);
        let mut tx = self.begin().await;
        sqlx::query(
            "INSERT INTO messaging_sessions
                (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
                 channel, account_id, recipient_address, address_hash, locale, status,
                 ai_review, questions_snapshot, notice_snapshot, contact_permission, started_by,
                 started_at)
             SELECT gen_random_uuid(), organization_id, business_unit_id, job_id, id,
                 candidate_id, 'sms', $2, $3, $4, 'en-US', 'awaiting_consent', 'pending', '[]',
                 '[]', '{}', '{}', now()
             FROM applications WHERE id = $1",
        )
        .bind(application)
        .bind(account)
        .bind(PHONE)
        .bind(&hash[..])
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn suppress_sms(&self, unit: Option<BusinessUnitId>) {
        let hash = self.key.address_digest(self.org, ChannelKind::Sms, PHONE);
        let mut tx = self.begin().await;
        sqlx::query(
            "INSERT INTO messaging_suppressions
                (organization_id, channel, address_hash, business_unit_id, source, created_at)
             VALUES ($1, 'sms', $2, $3, 'keyword', now())",
        )
        .bind(self.org.as_uuid())
        .bind(&hash[..])
        .bind(unit.map(BusinessUnitId::as_uuid))
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    /// The reason each channel of the application's pack is unavailable to `scope`.
    async fn routes(
        &self,
        unit: BusinessUnitId,
        application: Uuid,
        scope: &CallerScope,
        email_configured: bool,
    ) -> Vec<(ChannelKind, Option<Unavailable>)> {
        let mut tx = tenant_tx(&self.pool, self.org).await;
        channels(
            &mut tx,
            Some(&self.key),
            unit,
            application,
            scope,
            served(email_configured),
        )
        .await
        .unwrap()
        .expect("the application exists")
        .into_iter()
        .map(|route| (route.channel, route.unavailable()))
        .collect()
    }
}

/// Every phone adapter, and email when a sender is configured.
fn served(email: bool) -> &'static [ChannelKind] {
    if email {
        &ChannelKind::ALL
    } else {
        &ChannelKind::WITH_ACCOUNT
    }
}

fn unit_caller(unit: BusinessUnitId) -> CallerScope {
    CallerScope::Units(BTreeSet::from([unit]))
}

#[tokio::test]
async fn a_channel_needs_an_account_and_an_address() {
    let fixture = Fixture::new().await;
    let (_, application) = fixture.application(fixture.unit, "a@example.test").await;
    let org = CallerScope::Organization;

    // A US job: SMS, then email.
    assert_eq!(
        fixture.routes(fixture.unit, application, &org, false).await,
        [
            (ChannelKind::Sms, Some(Unavailable::NotConfigured)),
            (ChannelKind::Email, Some(Unavailable::NotConfigured)),
        ]
    );
    fixture.sms_account().await;
    assert_eq!(
        fixture.routes(fixture.unit, application, &org, true).await,
        [(ChannelKind::Sms, None), (ChannelKind::Email, None)]
    );

    let mut tx = fixture.begin().await;
    sqlx::query("UPDATE candidates SET phone = NULL, phone_digest = NULL")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        fixture.routes(fixture.unit, application, &org, true).await[0],
        (ChannelKind::Sms, Some(Unavailable::NoAddress))
    );
}

#[tokio::test]
async fn an_open_session_of_another_application_is_named_only_to_an_organization_caller() {
    let fixture = Fixture::new().await;
    let account = fixture.sms_account().await;
    let (_, mine) = fixture.application(fixture.unit, "a@example.test").await;
    let elsewhere = fixture.other_unit().await;
    let (_, other) = fixture.application(elsewhere, "b@example.test").await;
    fixture.open_session(other, account).await;

    assert_eq!(
        fixture
            .routes(fixture.unit, mine, &CallerScope::Organization, true)
            .await[0],
        (ChannelKind::Sms, Some(Unavailable::AddressBusy))
    );
    for scope in [unit_caller(fixture.unit), unit_caller(elsewhere)] {
        assert_eq!(
            fixture.routes(fixture.unit, mine, &scope, true).await[0],
            (ChannelKind::Sms, Some(Unavailable::Unavailable))
        );
    }
    // The application's own open session is not another one.
    assert_eq!(
        fixture
            .routes(elsewhere, other, &CallerScope::Organization, true)
            .await[0],
        (ChannelKind::Sms, None)
    );
}

#[tokio::test]
async fn a_suppression_is_named_only_to_a_caller_who_covers_its_unit() {
    let fixture = Fixture::new().await;
    fixture.sms_account().await;
    let (_, application) = fixture.application(fixture.unit, "a@example.test").await;
    let other_unit = fixture.other_unit().await;
    fixture.suppress_sms(Some(other_unit)).await;

    for (scope, reason) in [
        (CallerScope::Organization, Unavailable::Suppressed),
        (unit_caller(other_unit), Unavailable::Suppressed),
        (unit_caller(fixture.unit), Unavailable::Unavailable),
    ] {
        assert_eq!(
            fixture
                .routes(fixture.unit, application, &scope, true)
                .await[0],
            (ChannelKind::Sms, Some(reason))
        );
    }
}

#[tokio::test]
async fn another_organizations_application_does_not_exist() {
    let fixture = Fixture::new().await;
    let (_, application) = fixture.application(fixture.unit, "a@example.test").await;
    let (stranger, _) = testing::create_organization(&fixture.pool, "stranger").await;

    let mut tx = tenant_tx(&fixture.pool, stranger).await;
    let routes = channels(
        &mut tx,
        Some(&fixture.key),
        fixture.unit,
        application,
        &CallerScope::Organization,
        served(true),
    )
    .await
    .unwrap();

    assert!(routes.is_none());
}
