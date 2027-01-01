//! The calendar sync, the interview messages, and the provider purge (interview scheduling spec
//! §7.6 step 5 and §7.10, ADR 0023 A4 and A6) on a real PostgreSQL 17 database, on rows the
//! tests write. Time is a manual clock and a provider call is held by the fake, so no test sleeps.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::ai::{Clock, ManualClock};
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::candidates::ValidCandidate;
use ats_core::country_packs::CountryPackRegistry;
use ats_core::db::{self, DbError};
use ats_core::email::{EmailError, RecordedEmail, RecordingEmailSender};
use ats_core::ids::{
    BusinessUnitId, CalendarConnectionId, CandidateId, OrganizationId, SchedulingLinkId, UserId,
};
use ats_core::privacy::audit::Actor;
use ats_core::privacy::erasure::{Erasure, Requester};
use ats_core::privacy::registry::CandidateRef;
use ats_core::queue::{
    CalendarSyncInput, CalendarSyncQueue, SchedulingMessage, SchedulingMessageInput,
};
use ats_core::repo;
use ats_core::scheduling::booking::end::end_confirmed_event;
use ats_core::scheduling::booking::jobs::CalendarSyncScheduler;
use ats_core::scheduling::booking::link::SchedulingLinkKey;
use ats_core::scheduling::booking::sync::{self, Outcome, Queues, SECOND_LOOKUP};
use ats_core::scheduling::booking::{ScheduledEventCancelReason, links, messages, sweep};
use ats_core::scheduling::calendar::{CalendarError, ReconnectReason};
use ats_core::scheduling::connections::CalendarProviders;
use ats_core::scheduling::pools::Writer;
use ats_core::secrets::{SecretContext, SecretKeys};
use ats_core::testing::calendar_sync::RecordingCalendarSyncQueue;
use ats_core::testing::fake_calendar::{FakeCalendarProvider, Hold, Method};
use ats_core::testing::pipeline::insert_application;
use ats_core::testing::scheduling_messages::RecordingSchedulingMessageQueue;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

const NOW: &str = "2027-03-01T08:00:00Z";
const ACCOUNT: &str = "account-ana";
const CANDIDATE_EMAIL: &str = "canary@example.test";

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn link_key() -> SchedulingLinkKey {
    SchedulingLinkKey::parse(testing::TEST_SCHEDULING_LINK_KEY).unwrap()
}

/// The recording queue, which also remembers the delay of each later run.
struct Syncs {
    queue: RecordingCalendarSyncQueue,
    delays: Mutex<Vec<Duration>>,
}

impl CalendarSyncQueue for Syncs {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a CalendarSyncInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        self.queue.enqueue(connection, input)
    }
}

impl CalendarSyncScheduler for Syncs {
    fn enqueue_after<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a CalendarSyncInput,
        delay: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        self.delays.lock().unwrap().push(delay);
        self.queue.enqueue(connection, input)
    }
}

struct World {
    _database: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    interviewer: UserId,
    candidate: CandidateId,
    keys: Arc<SecretKeys>,
    fake: FakeCalendarProvider,
    clock: Arc<ManualClock>,
    mail: Arc<RecordingEmailSender>,
    syncs: Syncs,
    messages: RecordingSchedulingMessageQueue,
}

impl World {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, unit) = testing::create_organization(&pool, "sync").await;
        let owner =
            testing::insert_user(&pool, org, "owner@example.test", OrgRole::Owner, None).await;
        let interviewer =
            testing::insert_user(&pool, org, "ana@example.test", OrgRole::Member, None).await;
        testing::insert_membership(&pool, org, interviewer, unit, BusinessUnitRole::Interviewer)
            .await;
        let candidate = testing::insert_candidate(
            &pool,
            org,
            unit,
            owner,
            "Canary Candidate",
            CANDIDATE_EMAIL,
            at(NOW),
        )
        .await;
        let key = "1:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
        let keys = SecretKeys::from_lookup(|_| Some(key.to_owned()))
            .unwrap()
            .unwrap();
        let fake = FakeCalendarProvider::new();
        fake.add_account(ACCOUNT, None);
        let syncs = Syncs {
            queue: RecordingCalendarSyncQueue::create(&pool).await,
            delays: Mutex::default(),
        };
        let messages = RecordingSchedulingMessageQueue::create(&pool).await;
        let world = Self {
            _database: database,
            pool,
            org,
            unit,
            owner,
            interviewer,
            candidate,
            keys: Arc::new(keys),
            fake,
            clock: Arc::new(ManualClock::new(at(NOW))),
            mail: Arc::default(),
            syncs,
            messages,
        };
        world.connect(ACCOUNT).await;
        world
    }

    /// A transaction of the organization, past row-level security's filter.
    async fn scoped(&self) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    async fn sql(&self, sql: &str) {
        let mut tx = self.scoped().await;
        sqlx::raw_sql(sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn value(&self, sql: &str) -> String {
        let mut tx = self.scoped().await;
        let value: Option<String> = sqlx::query_scalar(&format!("SELECT ({sql})::text"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        value.unwrap_or_else(|| "null".to_owned())
    }

    /// Connects the interviewer to `account`, replacing any connection.
    async fn connect(&self, account: &str) {
        let id = CalendarConnectionId::new();
        let token = self
            .keys
            .encrypt(
                format!("fake-refresh-{account}").as_bytes(),
                &SecretContext {
                    organization_id: self.org,
                    table: "calendar_connections",
                    column: "refresh_token",
                    row_id: Some(id.as_uuid()),
                },
            )
            .unwrap();
        let hex: String = token.iter().map(|byte| format!("{byte:02x}")).collect();
        self.disconnect().await;
        self.sql(&format!(
            "INSERT INTO calendar_connections (id, organization_id, user_id, provider,
                 provider_account_id, refresh_token, granted_scopes, status, revision,
                 token_version, created_at, updated_at)
             VALUES ('{}', '{}', '{}', 'google', '{account}', '\\x{hex}', '{{}}', 'active', 1, 1,
                     now(), now())",
            id.as_uuid(),
            self.org.as_uuid(),
            self.interviewer.as_uuid(),
        ))
        .await;
    }

    async fn disconnect(&self) {
        self.sql("DELETE FROM calendar_connections").await;
    }

    /// A confirmed one-hour event on 2027-03-02 at 10:00 UTC, as a booking writes it.
    async fn event(&self) -> Uuid {
        let application = insert_application(
            &self.pool,
            self.org,
            self.unit,
            self.candidate,
            self.owner,
            at(NOW),
        )
        .await;
        let link = Uuid::new_v4();
        let event = Uuid::new_v4();
        // The invitation reached the candidate's address.
        let digest: String = link_key()
            .recipient_digest(SchedulingLinkId::from_uuid(link), "email", CANDIDATE_EMAIL)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        self.sql(&format!(
            "INSERT INTO scheduling_links
                (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
                 stage_id, interviewer_user_id, title, duration_minutes, status, expires_at,
                 invitation_channel, invitation_delivery, sent_to_digest, created_by, created_at,
                 updated_at)
             VALUES ('{link}', '{org}', '{unit}', '{job}', '{application}', '{candidate}',
                     '{stage}', '{interviewer}', 'Canary title', 60, 'booked',
                     '2100-01-01T00:00:00Z', 'email', 'sent', '\\x{digest}',
                     jsonb_build_object('kind', 'user', 'id', '{owner}'), now(), now());
             INSERT INTO scheduled_events
                (id, organization_id, business_unit_id, job_id, application_id, link_id,
                 candidate_id, interviewer_user_id, provider, provider_account_id, starts_at,
                 ends_at, blocked_range, interviewer_time_zone, candidate_time_zone, status,
                 calendar_sync, sync_operation, reminder_channel, confirmation_delivery,
                 booked_at)
             VALUES ('{event}', '{org}', '{unit}', '{job}', '{application}', '{link}',
                     '{candidate}', '{interviewer}', 'google', '{ACCOUNT}',
                     '2027-03-02T10:00Z', '2027-03-02T11:00Z',
                     tstzrange('2027-03-02T10:00Z', '2027-03-02T11:00Z'), 'Europe/Lisbon',
                     'America/Sao_Paulo', 'confirmed', 'pending', 'create', 'email', 'pending',
                     '{NOW}')",
            org = self.org.as_uuid(),
            unit = self.unit.as_uuid(),
            job = application.job_id,
            application = application.application_id,
            stage = application.interview_stage_id,
            candidate = self.candidate.as_uuid(),
            interviewer = self.interviewer.as_uuid(),
            owner = self.owner.as_uuid(),
        ))
        .await;
        event
    }

    fn input(&self, event: Uuid) -> CalendarSyncInput {
        CalendarSyncInput {
            organization_id: self.org.as_uuid(),
            event_id: event,
        }
    }

    async fn sync(&self, event: Uuid) -> Outcome {
        let mut providers = CalendarProviders::default();
        providers.insert(Arc::new(self.fake.clone()));
        let settings = sync::Settings {
            providers,
            keys: Some(self.keys.clone()),
            clock: self.clock.clone(),
            lock_timeout: Duration::from_secs(60),
        };
        let queues = Queues {
            sync: &self.syncs,
            messages: &self.messages,
        };
        sync::sync(&self.pool, &settings, queues, self.input(event))
            .await
            .unwrap()
    }

    async fn deliver(&self, event: Uuid, message: SchedulingMessage) -> messages::Outcome {
        let settings = messages::Settings {
            sender: self.mail.clone(),
            public_origin: "https://veytor.example".to_owned(),
            link_key: link_key(),
            clock: self.clock.clone(),
            lock_timeout: Duration::from_secs(60),
            messaging: None,
        };
        let input = SchedulingMessageInput {
            organization_id: self.org.as_uuid(),
            event_id: event,
            message,
        };
        messages::deliver(&self.pool, &settings, input)
            .await
            .unwrap()
    }

    /// Connects `account` again and queues what failed for lack of it, as the callback does.
    async fn reconnect(&self) {
        self.connect(ACCOUNT).await;
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        sync::requeue_no_credential(
            &mut tx,
            &self.syncs,
            self.interviewer,
            "google",
            ACCOUNT,
            self.clock.now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    /// The notices the sync has queued, in order.
    async fn notices(&self) -> Vec<SchedulingMessage> {
        self.messages
            .jobs(&self.pool)
            .await
            .into_iter()
            .map(|job| job.message)
            .filter(|message| *message != SchedulingMessage::Confirmation)
            .collect()
    }

    /// `calendar_sync`, reason, operation, generation, attempts.
    async fn state(&self, event: Uuid) -> String {
        self.value(&format!(
            "SELECT concat_ws(' ', calendar_sync, coalesce(calendar_sync_reason, '-'),
                    sync_operation, sync_generation, sync_attempts)
             FROM scheduled_events WHERE id = '{event}'"
        ))
        .await
    }

    async fn confirmation(&self, event: Uuid) -> String {
        self.value(&format!(
            "SELECT concat_ws(' ', confirmation_delivery, coalesce(confirmation_channel, '-'))
             FROM scheduled_events WHERE id = '{event}'"
        ))
        .await
    }

    async fn cancel(&self, event: Uuid, reason: ScheduledEventCancelReason) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let cancelled = end_confirmed_event(
            &mut tx,
            &self.syncs,
            self.unit,
            ats_core::ids::ScheduledEventId::from_uuid(event),
            reason,
            self.clock.now(),
        )
        .await
        .unwrap();
        assert!(cancelled);
        tx.commit().await.unwrap();
    }

    /// The write that corrects the candidate's address, as a staff edit makes it.
    async fn correct_email(&self, email: &str) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let before = repo::candidates::get_for_update(&mut tx, self.unit, self.candidate)
            .await
            .unwrap()
            .unwrap();
        let candidate = ValidCandidate {
            full_name: before.full_name.clone().unwrap(),
            email: Some(email.to_owned()),
            phone: before.phone.clone(),
            tax_id: None,
            linkedin_url: None,
            postal_code: None,
            country: before.country,
            locale: before.locale,
        };
        repo::candidates::update(
            &mut tx,
            &testing::digest_keys(),
            self.unit,
            self.candidate,
            &candidate,
            at(NOW),
            at("2030-01-01T00:00:00Z"),
        )
        .await
        .unwrap()
        .unwrap();
        tx.commit().await.unwrap();
    }

    /// A staff user takes the link to hand it over.
    async fn share(&self) {
        let link = self.value("SELECT id FROM scheduling_links").await;
        let writer = Writer {
            actor: Actor::User(self.owner),
            trace_id: None,
            now: at(NOW),
        };
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        links::share(
            &mut tx,
            self.unit,
            SchedulingLinkId::from_uuid(link.parse().unwrap()),
            &writer,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn erase(&self) {
        let erasure =
            Erasure::new(self.pool.clone(), testing::digest_keys()).with_test_profiles(|country| {
                let mut profile = CountryPackRegistry::privacy_profile(country);
                profile.legal_hold_days = 0;
                profile
            });
        erasure.prepare().await.unwrap();
        let reference = CandidateRef {
            business_unit_id: self.unit,
            candidate_id: self.candidate,
            at: self.clock.now(),
        };
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        erasure
            .erase(&mut tx, &reference, Requester::Staff(self.owner), None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// How many sync tasks erasure put on the real queue for the event.
    async fn queued_purges(&self, event: Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM underway.task
             WHERE task_queue_name = 'scheduling.calendar_sync'
               AND input -> 'step_input' ->> 'event_id' = $1::text",
        )
        .bind(event)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    fn calls(&self) -> Vec<Method> {
        self.fake.calls().iter().map(|call| call.method).collect()
    }

    fn events_held(&self) -> usize {
        self.fake.events(ACCOUNT).len()
    }

    fn sent(&self) -> Vec<RecordedEmail> {
        self.mail.sent()
    }

    async fn messages_queued(&self) -> usize {
        self.messages.jobs(&self.pool).await.len()
    }

    async fn audit_actions(&self) -> String {
        let rows = self
            .value(
                "SELECT coalesce(json_agg(a ORDER BY a.occurred_at), '[]') FROM audit_logs a
                 WHERE a.action LIKE 'scheduling.%'",
            )
            .await;
        for private in ["Canary", CANDIDATE_EMAIL, ACCOUNT, "meet.example"] {
            assert!(!rows.contains(private), "{private}: {rows}");
        }
        self.value(
            "SELECT string_agg(action, ',' ORDER BY action) FROM audit_logs
             WHERE action LIKE 'scheduling.%'",
        )
        .await
    }

    /// A notice names the date, the time, and the event's ID, and nothing about the candidate.
    fn assert_notice(&self, email: &RecordedEmail, event: Uuid) {
        let text = format!("{}\n{}", email.email.subject(), email.email.text_body());
        assert!(text.contains("2027-03-02 10:00 (Europe/Lisbon)"), "{text}");
        assert!(text.contains(&event.to_string()), "{text}");
        for private in ["Canary", CANDIDATE_EMAIL] {
            assert!(!text.contains(private), "{private}: {text}");
        }
    }
}

#[tokio::test]
async fn a_booking_is_written_and_confirmed_in_the_candidates_zone_and_language() {
    let world = World::new().await;
    world.sql("UPDATE candidates SET locale = 'pt-BR'").await;
    let event = world.event().await;

    assert_eq!(world.sync(event).await, Outcome::Done);

    assert_eq!(world.state(event).await, "synced - create 1 1");
    let created = world.fake.events(ACCOUNT);
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].attendee_email.as_deref(), Some(CANDIDATE_EMAIL));
    let video = world.value("SELECT video_url FROM scheduled_events").await;
    assert_eq!(
        world.messages.jobs(&world.pool).await,
        [SchedulingMessageInput {
            organization_id: world.org.as_uuid(),
            event_id: event,
            message: SchedulingMessage::Confirmation,
        }]
    );

    world.deliver(event, SchedulingMessage::Confirmation).await;
    // A second run sends nothing more.
    world.deliver(event, SchedulingMessage::Confirmation).await;

    assert_eq!(world.confirmation(event).await, "sent email");
    let sent = world.sent();
    assert_eq!(sent.len(), 1);
    let body = sent[0].email.text_body();
    assert!(body.contains(&video), "{body}");
    assert!(
        body.contains("terça-feira, 2 de março de 2027, 07:00 (America/Sao_Paulo)"),
        "{body}"
    );
    assert_eq!(
        world.audit_actions().await,
        "scheduling.calendar_synced,scheduling.confirmation_sent"
    );
}

#[tokio::test]
async fn a_candidate_without_an_email_gets_an_event_with_no_attendee_and_no_message() {
    let world = World::new().await;
    world
        .sql("UPDATE candidates SET email = NULL, linkedin_url = 'https://www.linkedin.com/in/example'")
        .await;
    let event = world.event().await;

    world.sync(event).await;
    world.deliver(event, SchedulingMessage::Confirmation).await;

    assert_eq!(world.fake.events(ACCOUNT)[0].attendee_email, None);
    assert_eq!(world.confirmation(event).await, "skipped -");
    assert_eq!(world.sent().len(), 0);
}

#[tokio::test]
async fn a_busy_calendar_is_reported_and_a_retry_does_not_report_its_own_event() {
    let world = World::new().await;
    let busy = ats_core::scheduling::calendar::Interval {
        start: at("2027-03-02T10:30:00Z"),
        end: at("2027-03-02T11:30:00Z"),
    };
    world.fake.set_busy(ACCOUNT, vec![busy]);
    world.fake.withhold_join_url(true);
    let event = world.event().await;

    // The provider has not made the video link yet.
    assert_eq!(world.sync(event).await, Outcome::Retry);
    world.fake.withhold_join_url(false);
    assert_eq!(world.sync(event).await, Outcome::Done);

    assert_eq!(world.state(event).await, "synced conflict create 1 2");
    assert_eq!(world.events_held(), 1);
    assert_eq!(world.audit_actions().await, "scheduling.calendar_conflict");

    // Its own event, found by a later attempt, is no conflict.
    let other = World::new().await;
    other.fake.withhold_join_url(true);
    let event = other.event().await;
    other.sync(event).await;
    other.fake.set_busy(ACCOUNT, vec![busy]);
    other.fake.withhold_join_url(false);
    other.sync(event).await;
    assert_eq!(other.state(event).await, "synced - create 1 2");
}

#[tokio::test]
async fn five_failed_attempts_end_the_create_and_tell_the_links_creator() {
    let world = World::new().await;
    let event = world.event().await;

    for attempt in 1..=5 {
        world.fake.fail_next(1, CalendarError::Retryable);
        let outcome = world.sync(event).await;
        assert_eq!(outcome == Outcome::Done, attempt == 5, "{attempt}");
    }

    assert_eq!(world.state(event).await, "failed provider_error create 1 5");
    assert_eq!(world.notices().await, [SchedulingMessage::SyncFailed]);
    assert_eq!(world.messages_queued().await, 2);
    world.deliver(event, SchedulingMessage::SyncFailed).await;
    let sent = world.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].email.to()[0].address(), "owner@example.test");
    world.assert_notice(&sent[0], event);
    assert_eq!(
        world.audit_actions().await,
        "scheduling.calendar_sync_failed"
    );

    world.deliver(event, SchedulingMessage::Confirmation).await;
    let body = world.sent()[1].email.text_body().to_owned();
    assert!(
        body.contains("The team will send you the meeting link."),
        "{body}"
    );
}

#[tokio::test]
async fn an_interviewer_without_access_gets_no_provider_event() {
    let world = World::new().await;
    let event = world.event().await;
    world.sql("DELETE FROM business_unit_memberships").await;

    world.sync(event).await;

    assert_eq!(world.state(event).await, "failed access_revoked create 1 0");
    assert_eq!(world.calls(), []);

    // The create was never sent, so its delete is done at once.
    world.cancel(event, ScheduledEventCancelReason::Staff).await;
    assert_eq!(world.state(event).await, "synced - delete 2 0");
    assert_eq!(world.sync(event).await, Outcome::Done);
    assert_eq!(world.calls(), []);
    assert_eq!(world.notices().await, [SchedulingMessage::SyncFailed]);
}

#[tokio::test]
async fn erasure_leaves_a_refused_create_that_was_never_sent_alone() {
    let world = World::new().await;
    let event = world.event().await;
    world.disconnect().await;
    world.sync(event).await;
    assert_eq!(world.state(event).await, "failed no_credential create 1 0");

    world.erase().await;

    assert_eq!(world.state(event).await, "synced - delete 2 0");
    assert_eq!(world.queued_purges(event).await, 0);
}

#[tokio::test]
async fn a_refused_token_marks_the_connection_and_ends_the_create() {
    let world = World::new().await;
    let event = world.event().await;
    world.fake.fail_next(
        1,
        CalendarError::NeedsReconnect {
            reason: ReconnectReason::TokenRevoked,
        },
    );

    world.sync(event).await;

    assert_eq!(world.state(event).await, "failed no_credential create 1 1");
    assert_eq!(
        world.value("SELECT status FROM calendar_connections").await,
        "needs_reconnect"
    );
}

#[tokio::test]
async fn another_account_gets_no_call_for_an_event_of_the_old_one() {
    let world = World::new().await;
    let event = world.event().await;
    world.sync(event).await;
    world.cancel(event, ScheduledEventCancelReason::Staff).await;
    world.fake.add_account("account-new", None);
    world.connect("account-new").await;
    let before = world.calls().len();

    world.sync(event).await;

    assert_eq!(world.state(event).await, "failed no_credential delete 2 0");
    assert_eq!(world.calls().len(), before);
}

#[tokio::test]
async fn a_cancel_deletes_the_event_and_each_change_message_names_its_reason() {
    let world = World::new().await;
    let event = world.event().await;
    world.sync(event).await;

    world.cancel(event, ScheduledEventCancelReason::Staff).await;
    world.sync(event).await;

    assert_eq!(world.state(event).await, "synced - delete 2 1");
    assert_eq!(world.events_held(), 0);
    // The confirmation that was not sent is not sent.
    world.deliver(event, SchedulingMessage::Confirmation).await;
    assert_eq!(world.confirmation(event).await, "skipped -");
    // Another reason's message is not sent.
    world.deliver(event, SchedulingMessage::Cancelled).await;
    world.deliver(event, SchedulingMessage::Rescheduled).await;
    assert_eq!(world.sent().len(), 0);

    world.mail.fail_next(EmailError::Rejected {
        permanent: false,
        cause: ats_core::email::RejectionCause::Other,
    });
    assert_eq!(
        world
            .deliver(event, SchedulingMessage::CancelledByTeam)
            .await,
        messages::Outcome::Retry
    );
    world
        .deliver(event, SchedulingMessage::CancelledByTeam)
        .await;
    let sent = world.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        format!("{:?}", sent[0].email.idempotency_key()),
        format!(
            "{:?}",
            ats_core::email::IdempotencyKey::new(&format!("scheduling-change.{event}")).unwrap()
        )
    );

    // A redelivered task sends the same message, so the provider takes it for the first one.
    world
        .deliver(event, SchedulingMessage::CancelledByTeam)
        .await;
    let sent = world.sent();
    assert_eq!(sent[1].message_id, sent[0].message_id);
}

#[tokio::test]
async fn a_staff_cancel_that_leaves_the_link_open_says_until_when_to_book_again() {
    let world = World::new().await;
    let event = world.event().await;
    world.cancel(event, ScheduledEventCancelReason::Staff).await;

    for (locale, sentence) in [
        (
            "en-US",
            "You can choose another time with the booking link you already have, until \
             Saturday, March 20, 2027, 3:00 PM (America/Sao_Paulo).",
        ),
        (
            "pt-BR",
            "Você pode escolher outro horário pelo link de agendamento que já recebeu, até \
             sábado, 20 de março de 2027, 15:00 (America/Sao_Paulo).",
        ),
    ] {
        world
            .sql(&format!("UPDATE candidates SET locale = '{locale}'"))
            .await;
        let mut texts = Vec::new();
        // Booked, open, and open past its end.
        for link in [
            "status = 'booked', expires_at = '2027-03-20T18:00Z'",
            "status = 'open', expires_at = '2027-03-20T18:00Z'",
            "status = 'open', expires_at = '2027-03-01T08:00Z'",
        ] {
            world
                .sql(&format!("UPDATE scheduling_links SET {link}"))
                .await;
            world
                .deliver(event, SchedulingMessage::CancelledByTeam)
                .await;
            texts.push(world.sent().last().unwrap().email.text_body().to_owned());
        }
        assert!(texts[1].contains(sentence), "{}", texts[1]);
        assert!(!texts[0].contains(sentence), "{}", texts[0]);
        assert_eq!(texts[2], texts[0]);
    }
}

#[tokio::test]
async fn the_book_again_sentence_needs_a_link_the_candidate_holds() {
    const SENTENCE: &str = "with the booking link you already have";
    let world = World::new().await;
    let event = world.event().await;
    world.cancel(event, ScheduledEventCancelReason::Staff).await;
    world
        .sql("UPDATE candidates SET locale = 'en-US'; UPDATE scheduling_links SET status = 'open'")
        .await;
    let says_so = async || {
        world
            .deliver(event, SchedulingMessage::CancelledByTeam)
            .await;
        let sent = world.sent();
        sent.last().unwrap().email.text_body().contains(SENTENCE)
    };
    assert!(says_so().await, "sent to the current address");

    // A resend ends the version the candidate holds before the next one arrives.
    for delivery in ["pending", "sending", "failed"] {
        world
            .sql(&format!(
                "UPDATE scheduling_links SET invitation_delivery = '{delivery}'"
            ))
            .await;
        assert!(!says_so().await, "a resend that is {delivery}");
    }
    world
        .sql("UPDATE scheduling_links SET invitation_delivery = 'sent'")
        .await;

    world.correct_email("corrected@example.test").await;
    assert!(!says_so().await, "the address was corrected");

    world.share().await;
    assert!(says_so().await, "shared by staff");
    // A shared link is bound to no address, so a correction does not end it.
    world.correct_email("again@example.test").await;
    assert!(says_so().await, "shared, then corrected");
}

/// A cancelled event whose create was claimed, with nothing at the provider.
async fn ambiguous_cancel(world: &World) -> Uuid {
    let event = world.event().await;
    world.fake.fail_next(1, CalendarError::Retryable);
    world.sync(event).await;
    world.cancel(event, ScheduledEventCancelReason::Staff).await;
    event
}

#[tokio::test]
async fn an_ambiguous_delete_finds_a_late_create_one_hour_later() {
    let world = World::new().await;
    let event = ambiguous_cancel(&world).await;

    world.sync(event).await;
    assert_eq!(world.state(event).await, "pending - delete 2 1");
    assert_eq!(*world.syncs.delays.lock().unwrap(), [SECOND_LOOKUP]);
    // A task that runs early waits, and calls nothing.
    let before = world.calls().len();
    world.sync(event).await;
    assert_eq!(world.calls().len(), before);

    // The provider accepts the create now.
    late_create(&world, event).await;
    world.clock.advance(SECOND_LOOKUP);
    world.sync(event).await;

    assert_eq!(world.state(event).await, "synced - delete 2 2");
    assert_eq!(world.events_held(), 0);
}

/// The create that a client gave up on reaches the provider.
async fn late_create(world: &World, event: Uuid) {
    use ats_core::scheduling::calendar::{CalendarProvider, Credential, NewEvent};
    let credential = Credential::new(
        CalendarConnectionId::new(),
        1,
        ats_core::secret::Secret::new(format!("fake-refresh-{ACCOUNT}")),
    );
    world
        .fake
        .create_event(
            &credential,
            &NewEvent {
                scheduled_event_id: ats_core::ids::ScheduledEventId::from_uuid(event),
                title: "Canary title".to_owned(),
                organization_name: "Acme".to_owned(),
                starts_at: at("2027-03-02T10:00:00Z"),
                ends_at: at("2027-03-02T11:00:00Z"),
                attendee_email: Some(CANDIDATE_EMAIL.to_owned()),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn an_ambiguous_delete_that_neither_lookup_finds_ends_unverified() {
    let world = World::new().await;
    let event = ambiguous_cancel(&world).await;

    world.sync(event).await;
    world.clock.advance(SECOND_LOOKUP);
    world.sync(event).await;

    assert_eq!(world.state(event).await, "synced unverified delete 2 2");
    world.deliver(event, SchedulingMessage::Unverified).await;
    let sent = world.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].email.to()[0].address(), "ana@example.test");
    world.assert_notice(&sent[0], event);
    assert_eq!(
        world.audit_actions().await,
        "scheduling.provider_event_unverified"
    );
}

#[tokio::test]
async fn erasure_purges_completed_and_cancelled_events() {
    let world = World::new().await;
    let completed = world.event().await;
    world.sync(completed).await;
    world.clock.set(at("2027-03-05T00:00:00Z"));

    world.erase().await;

    assert_eq!(world.queued_purges(completed).await, 1);
    assert_eq!(world.state(completed).await, "pending - purge 2 0");
    world.sync(completed).await;
    assert_eq!(world.state(completed).await, "synced - purge 2 1");
    assert_eq!(world.events_held(), 0);
    assert!(world.calls().contains(&Method::PurgeEvent));
    assert!(!world.calls().contains(&Method::DeleteEvent));
    assert!(
        world
            .audit_actions()
            .await
            .contains("scheduling.provider_event_purged")
    );
}

#[tokio::test]
async fn a_create_that_ends_after_erasure_is_found_and_purged() {
    let world = Arc::new(World::new().await);
    let event = world.event().await;
    let mut hold = world.fake.hold_next(Method::CreateEvent);
    let running = tokio::spawn({
        let world = world.clone();
        async move { world.sync(event).await }
    });
    hold.reached().await;

    world.erase().await;
    // The purge waits for the claim of the running create.
    let before = world.calls().len();
    world.sync(event).await;
    assert_eq!(world.calls().len(), before);
    assert_eq!(world.syncs.delays.lock().unwrap().len(), 1);

    hold.release();
    running.await.unwrap();
    assert_eq!(world.events_held(), 1);
    assert_eq!(world.state(event).await, "pending - purge 2 0");
    world.clock.advance(Duration::from_secs(61));
    world.sync(event).await;

    assert_eq!(world.state(event).await, "synced - purge 2 1");
    assert_eq!(world.events_held(), 0);
    // The confirmation of an erased candidate is never sent.
    world.deliver(event, SchedulingMessage::Confirmation).await;
    assert_eq!(world.sent().len(), 0);
}

#[tokio::test]
async fn a_purge_without_the_account_asks_the_interviewer_to_delete_the_event() {
    let world = World::new().await;
    let event = world.event().await;
    world.sync(event).await;
    world.disconnect().await;

    world.erase().await;
    world.sync(event).await;

    assert_eq!(world.state(event).await, "failed no_credential purge 2 0");
    world.deliver(event, SchedulingMessage::ManualCleanup).await;
    let sent = world.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].email.to()[0].address(), "ana@example.test");
    world.assert_notice(&sent[0], event);
    assert!(
        world
            .audit_actions()
            .await
            .contains("scheduling.provider_event_purge_failed")
    );
}

#[tokio::test]
async fn an_ambiguous_create_a_disconnect_and_a_reconnect_still_purge_at_erasure() {
    let world = World::new().await;
    let event = world.event().await;
    world.fake.fail_next(1, CalendarError::Retryable);
    world.sync(event).await;
    late_create(&world, event).await;
    world.disconnect().await;
    world.sync(event).await;
    assert_eq!(world.state(event).await, "failed no_credential create 1 1");

    world.connect(ACCOUNT).await;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    sync::requeue_no_credential(
        &mut tx,
        &world.syncs,
        world.interviewer,
        "google",
        ACCOUNT,
        world.clock.now(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(world.state(event).await, "pending - create 2 0");
    world.erase().await;
    world.sync(event).await;

    assert_eq!(world.state(event).await, "synced - purge 3 1");
    assert_eq!(world.events_held(), 0);
}

#[tokio::test]
async fn erasure_leaves_an_event_that_was_never_sent_alone() {
    let world = World::new().await;
    let event = world.event().await;

    world.erase().await;

    assert_eq!(world.queued_purges(event).await, 0);
    assert_eq!(world.sync(event).await, Outcome::Done);
    assert_eq!(world.calls(), []);
}

#[tokio::test]
async fn the_sweep_queues_lost_work_after_15_minutes() {
    let world = World::new().await;
    let pending = world.event().await;
    let sweep = |now: Timestamp| {
        let world = &world;
        async move {
            sweep::sweep_events(
                &world.pool,
                &world.syncs,
                &world.messages,
                now,
                Duration::from_secs(5),
            )
            .await
            .unwrap();
        }
    };
    // The sweep reads the queue's tables, which the producer creates.
    ats_core::scheduling::booking::jobs::CalendarSyncProducer::build(world.pool.clone())
        .await
        .unwrap();

    sweep(at("2027-03-01T08:14:00Z")).await;
    assert_eq!(world.syncs.queue.jobs(&world.pool).await, []);
    sweep(at("2027-03-01T08:15:00Z")).await;
    assert_eq!(
        world.syncs.queue.jobs(&world.pool).await,
        [world.input(pending)]
    );
    assert_eq!(world.messages_queued().await, 0);

    // A written event whose confirmation is lost.
    world.sql("DELETE FROM test_scheduling_message_jobs").await;
    world
        .sql("UPDATE scheduled_events SET calendar_sync = 'synced'")
        .await;
    sweep(at("2027-03-01T08:15:00Z")).await;
    assert_eq!(world.messages_queued().await, 1);
}

#[tokio::test]
async fn the_second_lookup_is_queued_one_hour_later() {
    use ats_core::scheduling::booking::jobs::CalendarSyncProducer;

    let world = World::new().await;
    let producer = CalendarSyncProducer::build(world.pool.clone())
        .await
        .unwrap();

    let mut tx = world.pool.begin().await.unwrap();
    producer
        .enqueue_after(&mut tx, &world.input(Uuid::new_v4()), SECOND_LOOKUP)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let seconds: i64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM delay)::bigint FROM underway.task
         WHERE task_queue_name = 'scheduling.calendar_sync'",
    )
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(seconds, 3600);
}

/// Runs a sync on its own task and holds its next call of `method`.
async fn held(
    world: &Arc<World>,
    event: Uuid,
    method: Method,
) -> (Hold, tokio::task::JoinHandle<Outcome>) {
    let mut hold = world.fake.hold_next(method);
    let running = tokio::spawn({
        let world = world.clone();
        async move { world.sync(event).await }
    });
    hold.reached().await;
    (hold, running)
}

const REFUSED: CalendarError = CalendarError::NeedsReconnect {
    reason: ReconnectReason::TokenRevoked,
};
const PERMANENT: CalendarError = CalendarError::Permanent {
    code: "invalid_request",
};

#[tokio::test]
async fn a_token_refused_before_a_reconnect_does_not_end_the_event() {
    let world = Arc::new(World::new().await);
    let event = world.event().await;
    let (hold, running) = held(&world, event, Method::FindEvent).await;
    world.fake.fail_next(1, REFUSED);
    world.reconnect().await;
    hold.release();

    assert_eq!(running.await.unwrap(), Outcome::Retry);
    assert_eq!(world.state(event).await, "pending - create 1 1");
    assert_eq!(world.sync(event).await, Outcome::Done);
    assert_eq!(world.state(event).await, "synced - create 1 2");
}

fn overlapping() -> Vec<ats_core::scheduling::calendar::Interval> {
    vec![ats_core::scheduling::calendar::Interval {
        start: at("2027-03-02T10:30:00Z"),
        end: at("2027-03-02T11:30:00Z"),
    }]
}

#[tokio::test]
async fn a_create_that_timed_out_after_a_conflict_still_reports_it() {
    let world = World::new().await;
    world.fake.set_busy(ACCOUNT, overlapping());
    let event = world.event().await;
    world.fake.lose_next_answer(Method::CreateEvent);

    assert_eq!(world.sync(event).await, Outcome::Retry);
    assert_eq!(world.sync(event).await, Outcome::Done);

    assert_eq!(world.state(event).await, "synced conflict create 1 2");
}

#[tokio::test]
async fn an_event_closed_without_its_video_link_keeps_its_conflict() {
    // By a refusal at the claim.
    let world = World::new().await;
    world.fake.set_busy(ACCOUNT, overlapping());
    world.fake.withhold_join_url(true);
    let event = world.event().await;
    world.sync(event).await;
    world.sql("DELETE FROM business_unit_memberships").await;
    world.sync(event).await;
    assert_eq!(world.state(event).await, "synced conflict create 1 1");

    // By a call that fails for good.
    let world = World::new().await;
    world.fake.set_busy(ACCOUNT, overlapping());
    world.fake.withhold_join_url(true);
    let event = world.event().await;
    world.sync(event).await;
    world.fake.fail_next(1, PERMANENT);
    world.sync(event).await;
    assert_eq!(world.state(event).await, "synced conflict create 1 2");
}

#[tokio::test]
async fn an_interview_whose_start_has_passed_is_neither_created_nor_confirmed() {
    let after = at("2027-03-02T10:00:00Z");
    // Pending at its start.
    let world = World::new().await;
    let event = world.event().await;
    world.clock.set(after);
    world.sync(event).await;
    assert_eq!(world.state(event).await, "failed provider_error create 1 0");
    assert_eq!(world.calls(), []);
    world.deliver(event, SchedulingMessage::Confirmation).await;
    assert_eq!(world.confirmation(event).await, "skipped -");
    assert_eq!(world.sent().len(), 0);

    // Refused for lack of the connection, which comes back too late.
    let world = World::new().await;
    let event = world.event().await;
    world.disconnect().await;
    world.sync(event).await;
    world.clock.set(after);
    world.reconnect().await;
    assert_eq!(world.state(event).await, "failed no_credential create 1 0");
    assert_eq!(world.syncs.queue.jobs(&world.pool).await, []);
}

#[tokio::test]
async fn a_failed_notice_is_retried_and_each_failure_has_its_own_key() {
    let world = World::new().await;
    let event = world.event().await;
    world.fake.fail_next(1, PERMANENT);
    world.sync(event).await;
    world.mail.fail_next(EmailError::Rejected {
        permanent: false,
        cause: ats_core::email::RejectionCause::Other,
    });
    assert_eq!(
        world.deliver(event, SchedulingMessage::SyncFailed).await,
        messages::Outcome::Retry
    );
    world.deliver(event, SchedulingMessage::SyncFailed).await;

    world.cancel(event, ScheduledEventCancelReason::Staff).await;
    world.fake.fail_next(1, PERMANENT);
    world.sync(event).await;
    assert_eq!(world.state(event).await, "failed provider_error delete 2 1");
    world.deliver(event, SchedulingMessage::SyncFailed).await;

    assert_eq!(world.notices().await, [SchedulingMessage::SyncFailed; 2]);
    let keys: Vec<String> = world
        .sent()
        .iter()
        .map(|sent| format!("{:?}", sent.email.idempotency_key()))
        .collect();
    let key = |generation| {
        let key = format!("scheduling-notice.{event}.{generation}");
        format!("{:?}", ats_core::email::IdempotencyKey::new(&key).unwrap())
    };
    assert_eq!(keys, [key(1), key(2)]);
}

#[tokio::test]
async fn a_notice_is_not_sent_once_a_reconnect_has_queued_the_event_again() {
    let world = World::new().await;
    let event = world.event().await;
    world.disconnect().await;
    world.sync(event).await;
    world.reconnect().await;

    world.deliver(event, SchedulingMessage::SyncFailed).await;

    assert_eq!(world.sent().len(), 0);
}

#[tokio::test]
async fn erasure_purges_a_cancelled_event_whose_delete_failed() {
    let world = World::new().await;
    let event = world.event().await;
    world.sync(event).await;
    world.cancel(event, ScheduledEventCancelReason::Staff).await;
    world.fake.fail_next(1, PERMANENT);
    world.sync(event).await;
    assert_eq!(world.state(event).await, "failed provider_error delete 2 1");

    world.erase().await;
    world.sync(event).await;

    assert_eq!(world.state(event).await, "synced - purge 3 1");
    assert_eq!(world.events_held(), 0);
}

#[tokio::test]
async fn a_purge_and_a_delete_without_credential_complete_after_the_account_returns() {
    for purge in [true, false] {
        let world = World::new().await;
        let event = world.event().await;
        world.sync(event).await;
        if !purge {
            world.cancel(event, ScheduledEventCancelReason::Staff).await;
        }
        world.disconnect().await;
        if purge {
            world.erase().await;
        }
        world.sync(event).await;
        let operation = if purge { "purge" } else { "delete" };
        assert_eq!(
            world.state(event).await,
            format!("failed no_credential {operation} 2 0")
        );
        // Also after the interview's start.
        world.clock.set(at("2027-03-05T00:00:00Z"));
        world.reconnect().await;
        world.sync(event).await;

        assert_eq!(
            world.state(event).await,
            format!("synced - {operation} 3 1")
        );
        assert_eq!(world.events_held(), 0);
    }
}

/// An erased candidate whose create was sent and not answered.
async fn ambiguous_purge(world: &World) -> Uuid {
    let event = world.event().await;
    world.fake.fail_next(1, CalendarError::Retryable);
    world.sync(event).await;
    world.erase().await;
    event
}

#[tokio::test]
async fn an_ambiguous_purge_looks_again_one_hour_later() {
    for late in [true, false] {
        let world = World::new().await;
        let event = ambiguous_purge(&world).await;
        world.sync(event).await;
        assert_eq!(world.state(event).await, "pending - purge 2 1");
        if late {
            late_create(&world, event).await;
        }
        world.clock.advance(SECOND_LOOKUP);
        world.sync(event).await;

        assert_eq!(world.events_held(), 0);
        if late {
            assert_eq!(world.state(event).await, "synced - purge 2 2");
            assert_eq!(world.notices().await, []);
        } else {
            assert_eq!(world.state(event).await, "synced unverified purge 2 2");
            assert_eq!(world.notices().await, [SchedulingMessage::Unverified]);
        }
    }
}

#[tokio::test]
async fn a_purge_whose_lookups_all_fail_asks_for_a_manual_cleanup() {
    let world = World::new().await;
    let event = ambiguous_purge(&world).await;

    for _ in 0..5 {
        world.fake.fail_next(1, CalendarError::Retryable);
        world.sync(event).await;
    }

    assert_eq!(world.state(event).await, "failed provider_error purge 2 5");
    assert_eq!(world.notices().await, [SchedulingMessage::ManualCleanup]);
}

#[tokio::test]
async fn a_purge_has_its_own_attempts_after_a_create_that_spent_its_five() {
    let world = World::new().await;
    world.fake.withhold_join_url(true);
    let event = world.event().await;
    for _ in 0..5 {
        world.sync(event).await;
    }
    assert_eq!(world.state(event).await, "synced - create 1 5");

    world.erase().await;
    assert_eq!(world.state(event).await, "pending - purge 2 0");
    world.sync(event).await;

    assert_eq!(world.state(event).await, "synced - purge 2 1");
    assert_eq!(world.events_held(), 0);
}

#[tokio::test]
async fn a_change_while_a_call_runs_stops_the_create() {
    for cancel in [false, true] {
        let world = Arc::new(World::new().await);
        let event = world.event().await;
        let (hold, running) = held(&world, event, Method::FindEvent).await;
        if cancel {
            world.cancel(event, ScheduledEventCancelReason::Staff).await;
        } else {
            world.sql("DELETE FROM business_unit_memberships").await;
        }
        hold.release();
        running.await.unwrap();

        assert_eq!(world.calls(), [Method::FindEvent], "{cancel}");
    }
}
