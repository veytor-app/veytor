//! The booking transaction and the allocation (interview scheduling spec §7.6 and §7.7, ADR 0023
//! A4) on a real PostgreSQL 17 database. Concurrency is proven with real connections; lock waits
//! are observed, so no test sleeps.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::ai::BoxFuture;
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::db::{self, DbError};
use ats_core::ids::{BusinessUnitId, CalendarConnectionId, OrganizationId, UserId};
use ats_core::messaging::ChannelKind;
use ats_core::messaging::hash_key::HashKey;
use ats_core::queue::{CalendarSyncInput, CalendarSyncQueue};
use ats_core::scheduling::booking::access::{self, SchedulingContext};
use ats_core::scheduling::booking::book::{
    Booked, Booking, BookingError, BookingRequest, BookingSeam, DatabaseSeam, EligibleInterviewer,
};
use ats_core::scheduling::booking::end::end_confirmed_event;
use ats_core::scheduling::booking::link::{LinkToken, SchedulingLinkKey};
use ats_core::scheduling::booking::messaging::Messaging;
use ats_core::scheduling::booking::{ReminderChannel, ScheduledEventCancelReason};
use ats_core::scheduling::calendar::ProviderKind;
use ats_core::secret::Secret;
use ats_core::secrets::SecretKeys;
use ats_core::testing::calendar_sync::RecordingCalendarSyncQueue;
use ats_core::testing::fake_channel::{FakeChannel, RecordedBody};
use ats_core::testing::pipeline::insert_application;
use ats_core::testing::scheduling_reminders::RecordingSchedulingReminderQueue;
use ats_core::testing::{self, TestDatabase};
use base64::Engine as _;
use jiff::Timestamp;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

fn secret_keys() -> SecretKeys {
    let key = base64::engine::general_purpose::STANDARD.encode([9u8; 32]);
    SecretKeys::parse(&Secret::new(format!("1:{key}"))).unwrap()
}

/// The reading of the seam's clock, unless a test moves it.
const NOW: &str = "2094-03-01T08:00:00Z";

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// An instant of 2094-03-02, the day the tests book.
fn day(time: &str) -> Timestamp {
    at(&format!("2094-03-02T{time}:00Z"))
}

struct World {
    database: Arc<TestDatabase>,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    queue: RecordingCalendarSyncQueue,
    reminders: RecordingSchedulingReminderQueue,
    /// The adapters of the messaging channels. No account exists until a test adds one.
    whatsapp: FakeChannel,
    sms: FakeChannel,
}

#[derive(Clone, Copy)]
struct Link {
    id: Uuid,
    candidate: Uuid,
    context: SchedulingContext,
}

#[derive(Clone, Copy)]
enum Who {
    Pool(Uuid),
    One(UserId),
}

fn key() -> SchedulingLinkKey {
    SchedulingLinkKey::new([7; 32])
}

impl World {
    async fn new() -> Arc<Self> {
        let database = TestDatabase::create().await;
        let mut settings = database.settings();
        settings.max_connections = 30;
        let pool = db::connect(&settings).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, unit) = testing::create_organization(&pool, "booking").await;
        let owner =
            testing::insert_user(&pool, org, "owner@example.test", OrgRole::Owner, None).await;
        let queue = RecordingCalendarSyncQueue::create(&pool).await;
        let reminders = RecordingSchedulingReminderQueue::create(&pool).await;
        Arc::new(Self {
            reminders,
            database: Arc::new(database),
            pool,
            org,
            unit,
            owner,
            queue,
            whatsapp: FakeChannel::new(ChannelKind::Whatsapp),
            sms: FakeChannel::new(ChannelKind::Sms),
        })
    }

    /// A second organization in the same database.
    async fn neighbour(&self) -> Self {
        let (org, unit) = testing::create_organization(&self.pool, "elsewhere").await;
        let owner = testing::insert_user(
            &self.pool,
            org,
            "other-owner@example.test",
            OrgRole::Owner,
            None,
        )
        .await;
        Self {
            database: Arc::clone(&self.database),
            pool: self.pool.clone(),
            org,
            unit,
            owner,
            queue: self.queue,
            reminders: self.reminders,
            whatsapp: self.whatsapp.clone(),
            sms: self.sms.clone(),
        }
    }

    fn messaging(&self) -> Messaging {
        let encoded = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
        Messaging {
            channels: vec![Arc::new(self.whatsapp.clone()), Arc::new(self.sms.clone())],
            hash_key: HashKey::from_lookup(&|_| Some(encoded.clone()))
                .unwrap()
                .unwrap(),
            secret_keys: Arc::new(secret_keys()),
        }
    }

    async fn sql(&self, sql: &str) {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::raw_sql(sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn value(&self, sql: &str) -> String {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        let value = sqlx::query_scalar(&format!("SELECT ({sql})::text"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        value
    }

    /// A connected interviewer of the unit, in UTC, with a 15-minute buffer and a cap of 3.
    async fn interviewer(&self, name: &str) -> EligibleInterviewer {
        let email = format!("{name}@example.test");
        let user = testing::insert_user(&self.pool, self.org, &email, OrgRole::Member, None).await;
        testing::insert_membership(
            &self.pool,
            self.org,
            user,
            self.unit,
            BusinessUnitRole::Interviewer,
        )
        .await;
        let connection = CalendarConnectionId::new();
        let account = format!("account-{name}");
        self.sql(&format!(
            "INSERT INTO calendar_connections (id, organization_id, user_id, provider,
                 provider_account_id, refresh_token, granted_scopes, status, revision,
                 token_version, created_at, updated_at)
             VALUES ('{}', '{}', '{}', 'google', '{account}', '\\x00', '{{}}', 'active', 1, 1,
                     now(), now());
             INSERT INTO scheduling_preferences (organization_id, user_id, time_zone,
                 weekly_hours, buffer_minutes, daily_cap, revision, updated_at)
             VALUES ('{}', '{}', 'Etc/UTC', '{{}}', 15, 3, 1, now())",
            connection.as_uuid(),
            self.org.as_uuid(),
            user.as_uuid(),
            self.org.as_uuid(),
            user.as_uuid(),
        ))
        .await;
        EligibleInterviewer {
            interviewer: user,
            preferences_revision: 1,
            connection_id: connection,
            provider: ProviderKind::Google,
            provider_account_id: account,
            connection_revision: 1,
        }
    }

    async fn interview_pool(&self, allocation: &str, members: &[&EligibleInterviewer]) -> Uuid {
        let id = Uuid::new_v4();
        self.sql(&format!(
            "INSERT INTO interviewer_pools (id, organization_id, business_unit_id, name,
                 allocation, created_by, created_at, updated_at)
             VALUES ('{id}', '{}', '{}', '{id}', '{allocation}', '{{}}', now(), now())",
            self.org.as_uuid(),
            self.unit.as_uuid(),
        ))
        .await;
        for (position, member) in members.iter().enumerate() {
            self.sql(&format!(
                "INSERT INTO interviewer_pool_members (organization_id, business_unit_id,
                     pool_id, user_id, position)
                 VALUES ('{}', '{}', '{id}', '{}', {position})",
                self.org.as_uuid(),
                self.unit.as_uuid(),
                member.interviewer.as_uuid(),
            ))
            .await;
        }
        id
    }

    /// An open one-hour link of a new application, of a new candidate unless one is given.
    async fn link_for(&self, who: Who, candidate: Option<Uuid>) -> Link {
        let candidate = match candidate {
            Some(id) => ats_core::ids::CandidateId::from_uuid(id),
            None => {
                testing::insert_candidate(
                    &self.pool,
                    self.org,
                    self.unit,
                    self.owner,
                    "Canary Candidate",
                    &format!("{}@example.test", Uuid::new_v4().simple()),
                    at(NOW),
                )
                .await
            }
        };
        let application = insert_application(
            &self.pool,
            self.org,
            self.unit,
            candidate,
            self.owner,
            at(NOW),
        )
        .await;
        let id = Uuid::new_v4();
        let (pool, interviewer) = match who {
            Who::Pool(pool) => (format!("'{pool}'"), "NULL".to_owned()),
            Who::One(user) => ("NULL".to_owned(), format!("'{}'", user.as_uuid())),
        };
        self.sql(&format!(
            "INSERT INTO scheduling_links
                (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
                 stage_id, pool_id, interviewer_user_id, title, duration_minutes, status,
                 expires_at, invitation_channel, invitation_delivery, created_by, created_at,
                 updated_at)
             VALUES ('{id}', '{}', '{}', '{}', '{}', '{}', '{}', {pool}, {interviewer},
                     'Canary title', 60, 'open', '2100-01-01T00:00:00Z', 'email', 'pending',
                     '{{}}', now(), now())",
            self.org.as_uuid(),
            self.unit.as_uuid(),
            application.job_id,
            application.application_id,
            candidate.as_uuid(),
            application.interview_stage_id,
        ))
        .await;
        let token = LinkToken {
            link_id: ats_core::ids::SchedulingLinkId::from_uuid(id),
            link_version: 1,
        }
        .token(&key());
        let context = access::verify(&self.pool, &key(), &token)
            .await
            .unwrap()
            .unwrap();
        Link {
            id,
            candidate: candidate.as_uuid(),
            context,
        }
    }

    async fn link(&self, who: Who) -> Link {
        self.link_for(who, None).await
    }

    async fn book_with(
        &self,
        seam: &dyn BookingSeam,
        queue: &dyn CalendarSyncQueue,
        link: &Link,
        request: &BookingRequest,
    ) -> Result<Booked, BookingError> {
        Booking {
            pool: &self.pool,
            messaging: Some(&self.messaging()),
            link_key: &key(),
            queue,
            reminders: &self.reminders,
            seam,
            lock_timeout: Duration::from_secs(60),
        }
        .book(&link.context, request)
        .await
    }

    async fn book(
        &self,
        link: &Link,
        start: Timestamp,
        snapshot: &[&EligibleInterviewer],
    ) -> Result<Booked, BookingError> {
        self.book_with(
            &Clock::at(NOW),
            &self.queue,
            link,
            &request(start, snapshot),
        )
        .await
    }

    async fn events(&self) -> String {
        self.value("SELECT count(*) FROM scheduled_events WHERE status = 'confirmed'")
            .await
    }

    /// Nothing of a booking of `link` is stored.
    async fn assert_untouched(&self, link: &Link) {
        let id = link.id;
        assert_eq!(
            self.value(&format!(
                "SELECT count(*) FROM scheduled_events WHERE link_id = '{id}'"
            ))
            .await,
            "0"
        );
        assert_eq!(
            self.value(&format!(
                "SELECT status FROM scheduling_links WHERE id = '{id}'"
            ))
            .await,
            "open"
        );
        assert_eq!(
            self.value("SELECT count(*) FROM audit_logs WHERE action = 'scheduling.booked'")
                .await,
            self.events().await
        );
    }

    /// Books `link` while another transaction holds what `lock` takes, and runs `meanwhile`
    /// in that transaction once the booking waits for it.
    async fn book_behind(
        self: &Arc<Self>,
        lock: &str,
        meanwhile: &str,
        seam: Arc<dyn BookingSeam>,
        link: Link,
        request: BookingRequest,
    ) -> (Link, Result<Booked, BookingError>) {
        let mut holder = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.as_uuid().to_string())
            .execute(&mut *holder)
            .await
            .unwrap();
        sqlx::raw_sql(lock).execute(&mut *holder).await.unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *holder)
            .await
            .unwrap();
        let world = Arc::clone(self);
        let task = tokio::spawn(async move {
            let result = world
                .book_with(seam.as_ref(), &world.queue, &link, &request)
                .await;
            (link, result)
        });
        testing::until_waiters_on(&self.pool, pid, 1).await;
        sqlx::raw_sql(meanwhile)
            .execute(&mut *holder)
            .await
            .unwrap();
        holder.commit().await.unwrap();
        task.await.unwrap()
    }
}

fn request(start: Timestamp, snapshot: &[&EligibleInterviewer]) -> BookingRequest {
    BookingRequest {
        starts_at: start,
        candidate_time_zone: "America/Sao_Paulo".to_owned(),
        reminder_channel: ReminderChannel::Email,
        reminder_offer: None,
        snapshot: snapshot.iter().map(|&eligible| eligible.clone()).collect(),
        trace_id: None,
    }
}

/// A seam with a clock the test sets, and optionally a barrier after the candidate lock.
struct Clock {
    now: Mutex<Timestamp>,
    barrier: Option<tokio::sync::Barrier>,
    without_interviewer_lock: bool,
}

impl Clock {
    fn at(now: &str) -> Self {
        Self {
            now: Mutex::new(at(now)),
            barrier: None,
            without_interviewer_lock: false,
        }
    }

    fn overlapping() -> Self {
        Self {
            barrier: Some(tokio::sync::Barrier::new(2)),
            ..Self::at(NOW)
        }
    }

    fn set(&self, now: Timestamp) {
        *self.now.lock().unwrap() = now;
    }
}

impl BookingSeam for Clock {
    fn read_clock<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
    ) -> BoxFuture<'a, Result<Timestamp, DbError>> {
        Box::pin(async move { Ok(*self.now.lock().unwrap()) })
    }

    fn after_candidate_lock(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if let Some(barrier) = &self.barrier {
                barrier.wait().await;
            }
        })
    }

    fn skips_interviewer_lock(&self) -> bool {
        self.without_interviewer_lock
    }
}

/// Runs the bookings at once, each on its own connection.
async fn race(
    world: &Arc<World>,
    seam: Clock,
    bookings: Vec<(Link, BookingRequest)>,
) -> Vec<Result<Booked, BookingError>> {
    let seam = Arc::new(seam);
    let tasks: Vec<_> = bookings
        .into_iter()
        .map(|(link, request)| {
            let (world, seam) = (Arc::clone(world), Arc::clone(&seam));
            tokio::spawn(async move {
                world
                    .book_with(seam.as_ref(), &world.queue, &link, &request)
                    .await
            })
        })
        .collect();
    let mut results = Vec::new();
    for task in tasks {
        results.push(task.await.unwrap());
    }
    results
}

fn booked(results: &[Result<Booked, BookingError>]) -> Vec<Booked> {
    results
        .iter()
        .filter_map(|r| r.as_ref().ok())
        .copied()
        .collect()
}

fn unavailable(results: &[Result<Booked, BookingError>]) -> usize {
    results
        .iter()
        .filter(|r| matches!(r, Err(BookingError::SlotUnavailable)))
        .count()
}

#[tokio::test]
async fn a_booking_writes_the_event_the_link_the_cursor_the_audit_row_and_the_job() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let pool = world.interview_pool("round_robin", &[&ana]).await;
    let link = world.link(Who::Pool(pool)).await;
    let candidates = testing::snapshot(&world.pool, "candidates").await;

    let booked = world.book(&link, day("10:00"), &[&ana]).await.unwrap();

    assert_eq!(booked.interviewer, ana.interviewer);
    let event = booked.event_id.as_uuid();
    assert_eq!(
        world
            .value(&format!(
                "SELECT concat_ws(' ', status, calendar_sync, sync_operation,
                        confirmation_delivery, reminder_channel, provider, provider_account_id,
                        candidate_time_zone, interviewer_time_zone,
                        ends_at - starts_at, upper(blocked_range) - ends_at)
                 FROM scheduled_events WHERE id = '{event}'"
            ))
            .await,
        "confirmed pending create pending email google account-ana America/Sao_Paulo Etc/UTC \
         01:00:00 00:15:00"
    );
    assert_eq!(
        world.value("SELECT status FROM scheduling_links").await,
        "booked"
    );
    assert_eq!(
        world
            .value("SELECT round_robin_cursor FROM interviewer_pools")
            .await,
        ana.interviewer.as_uuid().to_string()
    );
    let audit = world
        .value("SELECT row_to_json(a) FROM audit_logs a WHERE action = 'scheduling.booked'")
        .await;
    assert!(audit.contains(&event.to_string()), "{audit}");
    for private in ["Canary", "@example.test", "account-ana", "Sao_Paulo"] {
        assert!(!audit.contains(private), "{private}: {audit}");
    }
    assert_eq!(
        world.queue.jobs(&world.pool).await,
        [CalendarSyncInput {
            organization_id: world.org.as_uuid(),
            event_id: event,
        }]
    );
    // A booking is not activity.
    assert_eq!(
        testing::snapshot(&world.pool, "candidates").await,
        candidates
    );
}

#[tokio::test]
async fn a_failure_after_the_last_write_leaves_nothing() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let pool = world.interview_pool("least_busy", &[&ana]).await;
    let link = world.link(Who::Pool(pool)).await;

    let failed = world
        .book_with(
            &Clock::at(NOW),
            &world.queue.failing(),
            &link,
            &request(day("10:00"), &[&ana]),
        )
        .await;

    assert!(matches!(failed, Err(BookingError::Db(_))), "{failed:?}");
    world.assert_untouched(&link).await;
    assert_eq!(world.queue.jobs(&world.pool).await, []);
    assert_eq!(
        world
            .value("SELECT count(round_robin_cursor) FROM interviewer_pools")
            .await,
        "0"
    );
}

#[tokio::test]
async fn the_reminder_choice_follows_the_candidates_email() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let link = world.link(Who::One(ana.interviewer)).await;
    let with = |channel| BookingRequest {
        reminder_channel: channel,
        reminder_offer: None,
        ..request(day("10:00"), &[&ana])
    };
    let try_with = async |channel| {
        world
            .book_with(&Clock::at(NOW), &world.queue, &link, &with(channel))
            .await
    };
    for channel in [
        ReminderChannel::None,
        ReminderChannel::Whatsapp,
        ReminderChannel::Sms,
    ] {
        assert!(matches!(
            try_with(channel).await,
            Err(BookingError::ReminderChannelRefused)
        ));
    }
    world
        .sql("UPDATE candidates SET email = NULL, linkedin_url = 'https://www.linkedin.com/in/example'")
        .await;
    assert!(matches!(
        try_with(ReminderChannel::Email).await,
        Err(BookingError::ReminderDestinationChanged)
    ));
    world.assert_untouched(&link).await;
    try_with(ReminderChannel::None).await.unwrap();
    assert_eq!(
        world
            .value("SELECT reminder_channel FROM scheduled_events")
            .await,
        "none"
    );
}

#[tokio::test]
async fn an_unknown_time_zone_and_a_start_off_the_rules_are_refused() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let link = world.link(Who::One(ana.interviewer)).await;
    let unknown = BookingRequest {
        candidate_time_zone: "Mars/Olympus".to_owned(),
        ..request(day("10:00"), &[&ana])
    };
    assert!(matches!(
        world
            .book_with(&Clock::at(NOW), &world.queue, &link, &unknown)
            .await,
        Err(BookingError::TimeZoneUnknown)
    ));
    // Off the grid, within the 12 hours of notice, in the past, past the 14 days of horizon.
    for start in [
        day("10:05"),
        at("2094-03-01T19:45:00Z"),
        at("2094-02-28T10:00:00Z"),
        at("2094-03-15T08:15:00Z"),
    ] {
        assert!(
            matches!(
                world.book(&link, start, &[&ana]).await,
                Err(BookingError::StartRefused)
            ),
            "{start}"
        );
    }
    world.assert_untouched(&link).await;
    // Both limits are inside.
    world
        .book(&link, at("2094-03-01T20:00:00Z"), &[&ana])
        .await
        .unwrap();
    let other = world.link(Who::One(ana.interviewer)).await;
    world
        .book(&other, at("2094-03-15T08:00:00Z"), &[&ana])
        .await
        .unwrap();
}

/// The clock is read after the last lock: what passes while the booking waits for the
/// connection row counts.
#[tokio::test]
async fn notice_horizon_and_start_that_pass_during_a_lock_wait_book_nothing() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    // (reading when the booking starts, reading after the wait, start)
    for (before, after, start) in [
        (NOW, "2094-03-01T22:30:00Z", day("10:00")),
        (NOW, "2094-03-02T10:00:00Z", day("10:00")),
        ("2094-03-01T08:00:00Z", "2094-02-01T08:00:00Z", day("10:00")),
    ] {
        let link = world.link(Who::One(ana.interviewer)).await;
        let clock = Arc::new(Clock::at(before));
        let mut holder = world.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(world.org.as_uuid().to_string())
            .execute(&mut *holder)
            .await
            .unwrap();
        sqlx::query("SELECT 1 FROM calendar_connections FOR UPDATE")
            .execute(&mut *holder)
            .await
            .unwrap();
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *holder)
            .await
            .unwrap();
        let task = {
            let (world, clock) = (Arc::clone(&world), Arc::clone(&clock));
            let request = request(start, &[&ana]);
            tokio::spawn(async move {
                let result = world
                    .book_with(clock.as_ref(), &world.queue, &link, &request)
                    .await;
                (link, result)
            })
        };
        testing::until_waiters_on(&world.pool, pid, 1).await;
        clock.set(at(after));
        holder.commit().await.unwrap();
        let (link, result) = task.await.unwrap();
        assert!(
            matches!(result, Err(BookingError::StartRefused)),
            "{after}: {result:?}"
        );
        world.assert_untouched(&link).await;
    }
}

/// With the database's clock: the link expires after the booking's transaction began, so its
/// `now()` would still let it through.
#[tokio::test]
async fn a_link_that_expires_while_the_booking_waits_books_nothing() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let link = world.link(Who::One(ana.interviewer)).await;
    let soon = Timestamp::now().as_second() + 2 * 86_400;
    let start = Timestamp::from_second(soon - soon % 900).unwrap();
    let lock = format!(
        "SELECT 1 FROM candidates WHERE id = '{}' FOR UPDATE",
        link.candidate
    );
    let expire = format!(
        "UPDATE scheduling_links SET expires_at = clock_timestamp() WHERE id = '{}'",
        link.id
    );
    let (link, result) = world
        .book_behind(
            &lock,
            &expire,
            Arc::new(DatabaseSeam),
            link,
            request(start, &[&ana]),
        )
        .await;
    assert!(
        matches!(result, Err(BookingError::InvalidToken)),
        "{result:?}"
    );
    world.assert_untouched(&link).await;
}

#[tokio::test]
async fn a_link_that_changed_while_the_booking_waited_is_checked_under_its_lock() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    for change in [
        "link_version = 2",
        "status = 'cancelled', cancel_reason = 'staff'",
    ] {
        let link = world.link(Who::One(ana.interviewer)).await;
        let lock = format!(
            "SELECT 1 FROM candidates WHERE id = '{}' FOR UPDATE",
            link.candidate
        );
        let update = format!(
            "UPDATE scheduling_links SET {change} WHERE id = '{}'",
            link.id
        );
        let (_, result) = world
            .book_behind(
                &lock,
                &update,
                Arc::new(Clock::at(NOW)),
                link,
                request(day("10:00"), &[&ana]),
            )
            .await;
        assert!(
            matches!(result, Err(BookingError::InvalidToken)),
            "{change}: {result:?}"
        );
    }
    let erased = world.link(Who::One(ana.interviewer)).await;
    world
        .sql(&format!(
            "UPDATE candidates SET anonymized_at = now(), full_name = NULL, email = NULL
             WHERE id = '{}'",
            erased.candidate
        ))
        .await;
    assert!(matches!(
        world.book(&erased, day("10:00"), &[&ana]).await,
        Err(BookingError::InvalidToken)
    ));
    assert_eq!(world.events().await, "0");
}

#[tokio::test]
async fn each_change_after_the_snapshot_passes_the_slot_to_the_next_interviewer() {
    let world = World::new().await;
    let changes = [
        "DELETE FROM interviewer_pool_members WHERE user_id = '{}'",
        "DELETE FROM business_unit_memberships WHERE user_id = '{}'",
        "DELETE FROM calendar_connections WHERE user_id = '{}'",
        "UPDATE calendar_connections SET provider_account_id = provider_account_id || 'x',
             revision = revision + 1 WHERE user_id = '{}'",
        "UPDATE scheduling_preferences SET revision = revision + 1 WHERE user_id = '{}'",
    ];
    for (index, change) in changes.iter().enumerate() {
        let first = world.interviewer(&format!("first{index}")).await;
        let second = world.interviewer(&format!("second{index}")).await;
        let pool = world
            .interview_pool("round_robin", &[&first, &second])
            .await;
        let single = world.link(Who::One(first.interviewer)).await;
        let pooled = world.link(Who::Pool(pool)).await;
        world
            .sql(&change.replace("{}", &first.interviewer.as_uuid().to_string()))
            .await;

        // A single interviewer has nobody to pass the slot to. Pool membership is not theirs.
        if index > 0 {
            assert!(
                matches!(
                    world.book(&single, day("10:00"), &[&first]).await,
                    Err(BookingError::SlotUnavailable)
                ),
                "{change}"
            );
            world.assert_untouched(&single).await;
        }
        let booked = world
            .book(&pooled, day("14:00"), &[&first, &second])
            .await
            .unwrap();
        assert_eq!(booked.interviewer, second.interviewer, "{change}");
    }
}

#[tokio::test]
async fn the_allocation_uses_the_cursor_of_the_locked_pool() {
    let world = World::new().await;
    let (ana, bia) = (
        world.interviewer("ana").await,
        world.interviewer("bia").await,
    );
    let pool = world.interview_pool("round_robin", &[&ana, &bia]).await;
    let held = world.link(Who::Pool(pool)).await;
    let lock = format!("SELECT 1 FROM interviewer_pools WHERE id = '{pool}' FOR UPDATE");
    // Another booking took Ana's turn after the snapshot was read.
    let moved = format!(
        "UPDATE interviewer_pools SET round_robin_cursor = '{}'",
        ana.interviewer.as_uuid()
    );
    let (_, result) = world
        .book_behind(
            &lock,
            &moved,
            Arc::new(Clock::at(NOW)),
            held,
            request(day("10:00"), &[&ana, &bia]),
        )
        .await;
    assert_eq!(result.unwrap().interviewer, bia.interviewer);
}

#[tokio::test]
async fn round_robin_rotates_and_least_busy_takes_the_fewest_interviews() {
    let world = World::new().await;
    let (ana, bia) = (
        world.interviewer("ana").await,
        world.interviewer("bia").await,
    );
    let both = [&ana, &bia];
    let rotation = world.interview_pool("round_robin", &both).await;
    let mut chosen = Vec::new();
    for time in ["08:00", "10:00", "12:00"] {
        let link = world.link(Who::Pool(rotation)).await;
        let start = at(&format!("2094-03-09T{time}:00Z"));
        chosen.push(world.book(&link, start, &both).await.unwrap().interviewer);
    }
    assert_eq!(chosen, [ana.interviewer, bia.interviewer, ana.interviewer]);
    // Ana has two interviews around the day and Bia one; the rotation would say Bia anyway, so
    // the cursor is set to make it say Ana.
    let least = world.interview_pool("least_busy", &both).await;
    world
        .sql(&format!(
            "UPDATE interviewer_pools SET round_robin_cursor = '{}' WHERE id = '{least}'",
            bia.interviewer.as_uuid()
        ))
        .await;
    let link = world.link(Who::Pool(least)).await;
    let booked = world
        .book(&link, at("2094-03-10T10:00:00Z"), &both)
        .await
        .unwrap();
    assert_eq!(booked.interviewer, bia.interviewer);
}

#[tokio::test]
async fn todays_buffer_holds_on_both_sides_of_a_booking() {
    let world = World::new().await;
    let mut ana = world.interviewer("ana").await;
    let first = world.link(Who::One(ana.interviewer)).await;
    world.book(&first, day("12:00"), &[&ana]).await.unwrap();
    // The buffer grows after the booking.
    world
        .sql("UPDATE scheduling_preferences SET buffer_minutes = 30, revision = 2")
        .await;
    ana.preferences_revision = 2;
    let next = world.link(Who::One(ana.interviewer)).await;
    for start in [day("10:45"), day("13:15")] {
        assert!(matches!(
            world.book(&next, start, &[&ana]).await,
            Err(BookingError::SlotUnavailable)
        ));
    }
    world.book(&next, day("10:30"), &[&ana]).await.unwrap();
}

#[tokio::test]
async fn twenty_bookings_of_one_start_give_one_booking() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let mut bookings = Vec::new();
    for _ in 0..20 {
        let link = world.link(Who::One(ana.interviewer)).await;
        bookings.push((link, request(day("10:00"), &[&ana])));
    }
    let results = race(&world, Clock::at(NOW), bookings).await;
    assert_eq!(booked(&results).len(), 1, "{results:?}");
    assert_eq!(unavailable(&results), 19, "{results:?}");
}

#[tokio::test]
async fn two_overlapping_bookings_of_one_link_give_one_booking() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let link = world.link(Who::One(ana.interviewer)).await;
    let results = race(
        &world,
        Clock::overlapping(),
        vec![
            (link, request(day("10:00"), &[&ana])),
            (link, request(day("14:00"), &[&ana])),
        ],
    )
    .await;
    assert_eq!(booked(&results).len(), 1, "{results:?}");
    assert!(
        results
            .iter()
            .any(|r| matches!(r, Err(BookingError::LinkAlreadyBooked))),
        "{results:?}"
    );
}

#[tokio::test]
async fn one_candidate_books_two_applications_at_once() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let first = world.link(Who::One(ana.interviewer)).await;
    let second = world
        .link_for(Who::One(ana.interviewer), Some(first.candidate))
        .await;
    let results = race(
        &world,
        Clock::overlapping(),
        vec![
            (first, request(day("10:00"), &[&ana])),
            (second, request(day("14:00"), &[&ana])),
        ],
    )
    .await;
    assert_eq!(booked(&results).len(), 2, "{results:?}");
}

#[tokio::test]
async fn concurrent_bookings_respect_the_buffer_and_the_daily_cap() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let mut close = Vec::new();
    for time in ["10:00", "10:30"] {
        let link = world.link(Who::One(ana.interviewer)).await;
        close.push((link, request(day(time), &[&ana])));
    }
    let results = race(&world, Clock::at(NOW), close).await;
    assert_eq!(booked(&results).len(), 1, "{results:?}");
    assert_eq!(unavailable(&results), 1, "{results:?}");

    let link = world.link(Who::One(ana.interviewer)).await;
    world.book(&link, day("13:00"), &[&ana]).await.unwrap();
    let mut last = Vec::new();
    for time in ["16:00", "20:00"] {
        let link = world.link(Who::One(ana.interviewer)).await;
        last.push((link, request(day(time), &[&ana])));
    }
    let results = race(&world, Clock::at(NOW), last).await;
    assert_eq!(booked(&results).len(), 1, "{results:?}");
    assert_eq!(unavailable(&results), 1, "{results:?}");
}

#[tokio::test]
async fn a_pool_of_two_takes_two_bookings_of_one_start() {
    let world = World::new().await;
    let (ana, bia) = (
        world.interviewer("ana").await,
        world.interviewer("bia").await,
    );
    let pool = world.interview_pool("round_robin", &[&ana, &bia]).await;
    let mut bookings = Vec::new();
    for _ in 0..2 {
        let link = world.link(Who::Pool(pool)).await;
        bookings.push((link, request(day("10:00"), &[&ana, &bia])));
    }
    let chosen = booked(&race(&world, Clock::at(NOW), bookings).await);
    assert_eq!(chosen.len(), 2);
    assert_ne!(chosen[0].interviewer, chosen[1].interviewer);
}

/// The first in order is free in the snapshot but not under the lock: an interview at that time,
/// or the daily cap (spec §7.6 step 2.3).
#[tokio::test]
async fn a_pool_passes_over_the_first_in_order_who_is_already_booked() {
    for (held, asked) in [
        (&["10:00"][..], "10:00"),
        (&["10:00", "13:00", "16:00"][..], "20:00"),
    ] {
        let world = World::new().await;
        let (ana, bia) = (
            world.interviewer("ana").await,
            world.interviewer("bia").await,
        );
        for time in held {
            let link = world.link(Who::One(ana.interviewer)).await;
            world.book(&link, day(time), &[&ana]).await.unwrap();
        }
        let pool = world.interview_pool("round_robin", &[&ana, &bia]).await;
        let link = world.link(Who::Pool(pool)).await;

        let booked = world.book(&link, day(asked), &[&ana, &bia]).await.unwrap();

        assert_eq!(booked.interviewer, bia.interviewer, "{asked}");
        assert_eq!(
            world
                .value("SELECT round_robin_cursor FROM interviewer_pools")
                .await,
            bia.interviewer.as_uuid().to_string()
        );
    }
}

/// A zone the pinned database no longer knows drops its interviewer, not the pool.
#[tokio::test]
async fn an_interviewer_with_an_unknown_time_zone_is_passed_over() {
    let world = World::new().await;
    let (ana, bia) = (
        world.interviewer("ana").await,
        world.interviewer("bia").await,
    );
    let pool = world.interview_pool("round_robin", &[&ana, &bia]).await;
    world
        .sql(&format!(
            "UPDATE scheduling_preferences SET time_zone = 'Mars/Olympus' WHERE user_id = '{}'",
            ana.interviewer.as_uuid()
        ))
        .await;
    let single = world.link(Who::One(ana.interviewer)).await;
    assert!(matches!(
        world.book(&single, day("10:00"), &[&ana]).await,
        Err(BookingError::SlotUnavailable)
    ));
    let pooled = world.link(Who::Pool(pool)).await;
    let booked = world
        .book(&pooled, day("10:00"), &[&ana, &bia])
        .await
        .unwrap();
    assert_eq!(booked.interviewer, bia.interviewer);
}

/// The advisory lock is per interviewer, so only the constraint keeps one real calendar from
/// being booked twice after it changes hands.
#[tokio::test]
async fn a_calendar_that_changed_hands_is_not_booked_twice_at_one_instant() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let mut bia = world.interviewer("bia").await;
    let first = world.link(Who::One(ana.interviewer)).await;
    world.book(&first, day("10:00"), &[&ana]).await.unwrap();
    world
        .sql(&format!(
            "DELETE FROM calendar_connections WHERE user_id = '{}';
             UPDATE calendar_connections SET provider_account_id = '{}' WHERE user_id = '{}'",
            ana.interviewer.as_uuid(),
            ana.provider_account_id,
            bia.interviewer.as_uuid()
        ))
        .await;
    bia.provider_account_id.clone_from(&ana.provider_account_id);
    let second = world.link(Who::One(bia.interviewer)).await;

    let refused = world.book(&second, day("10:30"), &[&bia]).await;

    assert!(
        matches!(refused, Err(BookingError::SlotUnavailable)),
        "{refused:?}"
    );
    world.assert_untouched(&second).await;
    world.book(&second, day("14:00"), &[&bia]).await.unwrap();
}

/// Holds a booking after its last write, before its commit.
struct Held {
    queue: RecordingCalendarSyncQueue,
    reached: Mutex<Option<tokio::sync::oneshot::Sender<i32>>>,
    release: tokio::sync::Notify,
}

impl CalendarSyncQueue for Held {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a CalendarSyncInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.queue.enqueue(&mut *connection, input).await?;
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(connection)
                .await?;
            let reached = self.reached.lock().unwrap().take().unwrap();
            reached.send(pid).unwrap();
            self.release.notified().await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn without_the_interviewer_lock_the_exclusion_constraint_still_holds() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let first = world.link(Who::One(ana.interviewer)).await;
    let second = world.link(Who::One(ana.interviewer)).await;
    let (reached, pid) = tokio::sync::oneshot::channel();
    let held = Arc::new(Held {
        queue: world.queue,
        reached: Mutex::new(Some(reached)),
        release: tokio::sync::Notify::new(),
    });
    let unlocked = || Clock {
        without_interviewer_lock: true,
        ..Clock::at(NOW)
    };
    let winner = {
        let (world, held) = (Arc::clone(&world), Arc::clone(&held));
        let request = request(day("10:00"), &[&ana]);
        tokio::spawn(async move {
            world
                .book_with(&unlocked(), held.as_ref(), &first, &request)
                .await
        })
    };
    let pid = pid.await.unwrap();
    let loser = {
        let world = Arc::clone(&world);
        let request = request(day("10:30"), &[&ana]);
        tokio::spawn(async move {
            world
                .book_with(&unlocked(), &world.queue, &second, &request)
                .await
        })
    };
    testing::until_waiters_on(&world.pool, pid, 1).await;
    held.release.notify_one();
    winner.await.unwrap().unwrap();
    let refused = loser.await.unwrap();
    assert!(
        matches!(refused, Err(BookingError::SlotUnavailable)),
        "{refused:?}"
    );
    assert_eq!(world.events().await, "1");
}

/// A link of one organization books nobody of another, whatever the snapshot says.
#[tokio::test]
async fn an_interviewer_of_another_organization_is_never_booked() {
    let world = World::new().await;
    let other = world.neighbour().await;
    let ana = world.interviewer("ana").await;
    let eve = other.interviewer("eve").await;
    let pool = world.interview_pool("round_robin", &[&ana]).await;
    for who in [Who::Pool(pool), Who::One(ana.interviewer)] {
        let link = world.link(who).await;
        assert!(matches!(
            world.book(&link, day("10:00"), &[&eve]).await,
            Err(BookingError::SlotUnavailable)
        ));
        world.assert_untouched(&link).await;
    }
    // Eve can be booked, by a link of their own organization.
    let link = other.link(Who::One(eve.interviewer)).await;
    other.book(&link, day("10:00"), &[&eve]).await.unwrap();
    assert_eq!(world.events().await, "0");
}

mod allocation_properties {
    use ats_core::ids::UserId;
    use ats_core::scheduling::Interval;
    use ats_core::scheduling::availability::BookedInterview;
    use ats_core::scheduling::booking::allocation::{
        Contender, bookings_allow, choose, interviews_around, order,
    };
    use ats_core::scheduling::pools::Allocation;
    use ats_core::scheduling::tz;
    use jiff::{SignedDuration, Timestamp};
    use proptest::prelude::*;

    const DURATION: u16 = 60;

    fn start(quarter: i64) -> Timestamp {
        super::day("00:00") + SignedDuration::from_mins(quarter * 15)
    }

    fn held(start: Timestamp, buffer: u16) -> BookedInterview {
        let end = start + SignedDuration::from_mins(DURATION.into());
        BookedInterview {
            start,
            end,
            blocked: Interval {
                start,
                end: end + SignedDuration::from_mins(buffer.into()),
            },
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        /// Spec §7.7 over pools of 1 to 6 members and up to 40 bookings: the chosen member was
        /// free and passed the rules, `least_busy` passes over nobody less busy, and no member
        /// ends with interviews closer than the buffer or above the daily cap.
        #[test]
        fn every_choice_is_free_and_fair(
            size in 1usize..=6,
            least_busy in any::<bool>(),
            buffer in (0u16..=8).prop_map(|steps| steps * 15),
            cap in 1u16..=5,
            // Up to four days, and which members step 1 found free.
            requests in prop::collection::vec((0i64..384, 0u8..64), 1..=40),
        ) {
            let members: Vec<UserId> = (0..size).map(|_| UserId::new()).collect();
            let allocation = if least_busy {
                Allocation::LeastBusy
            } else {
                Allocation::RoundRobin
            };
            let zone = tz::zone("America/New_York").unwrap();
            let mut booked: Vec<Vec<BookedInterview>> = vec![Vec::new(); size];
            let mut cursor = None;
            for (quarter, free) in requests {
                let start = start(quarter);
                let contenders: Vec<Contender> = (0..size)
                    .filter(|index| free & (1 << index) != 0)
                    .map(|index| Contender {
                        interviewer: members[index],
                        time_zone: zone.clone(),
                        buffer_minutes: buffer,
                        daily_cap: cap,
                        booked: booked[index].clone(),
                    })
                    .collect();
                let passes = |contender: &Contender| {
                    bookings_allow(start, DURATION, &zone, buffer, cap, &contender.booked)
                };
                let chosen = choose(allocation, &members, cursor, start, DURATION, &contenders);
                let Some(chosen) = chosen else {
                    prop_assert!(!contenders.iter().any(passes));
                    continue;
                };
                let winner = contenders.iter().find(|c| c.interviewer == chosen).unwrap();
                if least_busy {
                    for other in contenders.iter().filter(|c| passes(c)) {
                        prop_assert!(
                            interviews_around(winner, start) <= interviews_around(other, start)
                        );
                    }
                }
                let index = members.iter().position(|m| *m == chosen).unwrap();
                booked[index].push(held(start, buffer));
                cursor = Some(chosen);
            }
            for events in &booked {
                for (index, one) in events.iter().enumerate() {
                    let date = zone.wall_clock(one.start).date();
                    let same_day = events
                        .iter()
                        .filter(|other| zone.wall_clock(other.start).date() == date)
                        .count();
                    prop_assert!(same_day <= usize::from(cap));
                    for other in &events[index + 1..] {
                        let buffer = SignedDuration::from_mins(buffer.into());
                        prop_assert!(
                            other.start >= one.end + buffer || one.start >= other.end + buffer
                        );
                    }
                }
            }
        }

        #[test]
        fn round_robin_with_everyone_free_is_the_rotation(size in 1usize..=6, turns in 1usize..=40) {
            let members: Vec<UserId> = (0..size).map(|_| UserId::new()).collect();
            let zone = tz::zone("Etc/UTC").unwrap();
            let mut cursor = None;
            for turn in 0..turns {
                let contenders: Vec<Contender> = members
                    .iter()
                    .rev()
                    .map(|member| Contender {
                        interviewer: *member,
                        time_zone: zone.clone(),
                        buffer_minutes: 0,
                        daily_cap: 1,
                        booked: Vec::new(),
                    })
                    .collect();
                let first = order(Allocation::RoundRobin, &members, cursor, start(0), &contenders)[0];
                prop_assert_eq!(first, members[turn % size]);
                cursor = Some(first);
            }
        }
    }

    #[test]
    fn least_busy_counts_seven_local_days_around_the_slot() {
        let zone = tz::zone("Asia/Kathmandu").unwrap();
        let slot = super::at("2094-03-10T12:00:00Z");
        let count = |start: &str| {
            interviews_around(
                &Contender {
                    interviewer: UserId::new(),
                    time_zone: zone.clone(),
                    buffer_minutes: 0,
                    daily_cap: 1,
                    booked: vec![held(super::at(start), 0)],
                },
                slot,
            )
        };
        // Local midnight is 18:15Z of the day before.
        assert_eq!(count("2094-03-06T18:00:00Z"), 0);
        assert_eq!(count("2094-03-06T18:15:00Z"), 1);
        assert_eq!(count("2094-03-13T18:00:00Z"), 1);
        assert_eq!(count("2094-03-13T18:15:00Z"), 0);
    }
}

/// The state of an event's provider write, as one line.
async fn sync_state(world: &World, event: Uuid) -> String {
    world
        .value(&format!(
            "SELECT concat_ws(' ', status, cancel_reason, sync_operation, calendar_sync,
                 sync_generation, sync_attempts, sync_claim_token IS NULL,
                 sync_claimed_until IS NOT NULL, cancelled_at IS NOT NULL)
             FROM scheduled_events WHERE id = '{event}'"
        ))
        .await
}

async fn end(
    world: &World,
    queue: &dyn CalendarSyncQueue,
    event: ats_core::ids::ScheduledEventId,
) -> Result<bool, DbError> {
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let ended = end_confirmed_event(
        &mut tx,
        queue,
        world.unit,
        event,
        ScheduledEventCancelReason::Staff,
        at(NOW),
    )
    .await;
    match ended {
        Ok(_) => tx.commit().await.unwrap(),
        Err(_) => tx.rollback().await.unwrap(),
    }
    ended
}

#[tokio::test]
async fn ending_an_event_starts_the_provider_delete_with_a_new_budget() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let link = world.link(Who::One(ana.interviewer)).await;
    let booked = world.book(&link, day("10:00"), &[&ana]).await.unwrap();
    let id = booked.event_id.as_uuid();
    world
        .sql(&format!(
            "UPDATE scheduled_events SET calendar_sync = 'sending', sync_attempts = 3,
                 sync_claim_token = gen_random_uuid(), sync_claimed_until = now()
             WHERE id = '{id}'"
        ))
        .await;
    let jobs = world.queue.jobs(&world.pool).await.len();

    let failing = world.queue.failing();
    assert!(end(&world, &failing, booked.event_id).await.is_err());
    assert_eq!(world.events().await, "1");

    assert!(end(&world, &world.queue, booked.event_id).await.unwrap());
    // The claim's deadline stays, so that a delete waits for a create that still runs.
    assert_eq!(
        sync_state(&world, id).await,
        "cancelled staff delete pending 2 0 t t t"
    );
    assert_eq!(world.queue.jobs(&world.pool).await.len(), jobs + 1);

    assert!(!end(&world, &world.queue, booked.event_id).await.unwrap());
    assert_eq!(world.queue.jobs(&world.pool).await.len(), jobs + 1);
}

#[tokio::test]
async fn ending_an_event_whose_create_never_ran_leaves_nothing_to_delete() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let link = world.link(Who::One(ana.interviewer)).await;
    let booked = world.book(&link, day("10:00"), &[&ana]).await.unwrap();

    assert!(end(&world, &world.queue, booked.event_id).await.unwrap());

    assert_eq!(
        sync_state(&world, booked.event_id.as_uuid()).await,
        "cancelled staff delete synced 2 0 t f t"
    );
}

#[path = "scheduling_book/reminders.rs"]
mod reminders;

#[path = "scheduling_book/messaging.rs"]
mod messaging;
