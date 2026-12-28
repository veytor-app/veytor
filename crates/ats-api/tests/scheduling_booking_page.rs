//! The booking page operations, the staff cancel, and the interviewer's feed over HTTP
//! (interview scheduling spec §7.5 and §7.6).

mod common;

use std::sync::Arc;

use ats_api::app::{ApiConfig, PreparedApi};
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::email::RecordingEmailSender;
use ats_core::ids::{BusinessUnitId, CalendarConnectionId, OrganizationId, UserId};
use ats_core::queue::SchedulingMessage;
use ats_core::scheduling::Interval;
use ats_core::scheduling::booking::jobs::{CALENDAR_SYNC_JOB, CONFIRMATION_JOB, REMINDER_JOB};
use ats_core::scheduling::booking::sweep;
use ats_core::scheduling::calendar::CalendarError;
use ats_core::secrets::SecretContext;
use ats_core::testing;
use ats_core::testing::calendar_sync::RecordingCalendarSyncQueue;
use ats_core::testing::fake_calendar::{FakeCalendarProvider, Method};
use ats_core::testing::scheduling_messages::RecordingSchedulingMessageQueue;
use ats_core::testing::scheduling_reminders::RecordingSchedulingReminderQueue;
use axum::body::Body;
use axum::http::Request;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use uuid::Uuid;

use common::{AuthApp, ORIGIN, TestResponse, call};

const STATE: &str = "/v1/scheduling/current";

struct World {
    app: Arc<AuthApp>,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    token: String,
    provider: FakeCalendarProvider,
    sync: RecordingCalendarSyncQueue,
    messages: RecordingSchedulingMessageQueue,
}

/// A session that is live at the clock's time, which is the real one here.
async fn session(app: &AuthApp, org: OrganizationId, user: UserId) -> String {
    testing::insert_session(&app.pool, org, user, Timestamp::now())
        .await
        .cookie_value()
        .to_owned()
}

/// A candidate's link, as they hold it.
struct Link {
    id: String,
    candidate: Uuid,
    application: Uuid,
    token: String,
}

/// 10:00 UTC, `days` from today.
fn slot(days: i64) -> Timestamp {
    let day = Timestamp::now().as_second() / 86_400 + days;
    Timestamp::from_second(day * 86_400 + 10 * 3_600).expect("an instant")
}

impl World {
    async fn new() -> Self {
        let mut app = AuthApp::with_email(Arc::new(RecordingEmailSender::new())).await;
        // Verification reads the database clock, so the application's clock starts there too.
        app.clock.set(Timestamp::now());
        let (org, unit) = testing::create_organization(&app.pool, "booking").await;
        let owner = testing::insert_user(
            &app.pool,
            org,
            "owner@booking.example",
            OrgRole::Owner,
            None,
        )
        .await;
        let token = session(&app, org, owner).await;
        let provider = FakeCalendarProvider::new();
        let sync = RecordingCalendarSyncQueue::create(&app.pool).await;
        let messages = RecordingSchedulingMessageQueue::create(&app.pool).await;
        let reminders = RecordingSchedulingReminderQueue::create(&app.pool).await;
        let calendar = Arc::new(provider.clone());
        app.configure_scheduling(|state| {
            state
                .with_calendar_provider(calendar)
                .with_scheduling_queues(Arc::new(sync), Arc::new(messages), Arc::new(reminders))
        });
        let world = Self {
            app: Arc::new(app),
            org,
            unit,
            owner,
            token,
            provider,
            sync,
            messages,
        };
        world.connect(owner, &world.token, "owner").await;
        world
    }

    /// The same application seen from another unit, with `owner` of `org` acting.
    fn at(&self, org: OrganizationId, unit: BusinessUnitId, owner: UserId, token: String) -> Self {
        Self {
            app: self.app.clone(),
            org,
            unit,
            owner,
            token,
            provider: self.provider.clone(),
            sync: self.sync,
            messages: self.messages,
        }
    }

    /// A second organization, with its own owner and calendar.
    async fn another_organization(&self) -> Self {
        let pool = &self.app.pool;
        let (org, unit) = testing::create_organization(pool, "other").await;
        let email = "owner@other.example";
        let owner = testing::insert_user(pool, org, email, OrgRole::Owner, None).await;
        let token = session(&self.app, org, owner).await;
        let world = self.at(org, unit, owner, token);
        world.connect(owner, &world.token, "other").await;
        world
    }

    /// An interviewer of the unit, with a connected calendar and working hours.
    async fn interviewer(&self, account: &str) -> (UserId, String) {
        let pool = &self.app.pool;
        let email = format!("{account}@booking.example");
        let user = testing::insert_user(pool, self.org, &email, OrgRole::Member, None).await;
        let role = BusinessUnitRole::Interviewer;
        testing::insert_membership(pool, self.org, user, self.unit, role).await;
        let session = session(&self.app, self.org, user).await;
        self.connect(user, &session, account).await;
        (user, session)
    }

    /// Connects `user`'s calendar as `account` and saves working hours around the clock.
    async fn connect(&self, user: UserId, session: &str, account: &str) {
        let granted = self.provider.add_account(account, None);
        let id = CalendarConnectionId::new();
        let sealed = common::test_secret_keys()
            .encrypt(
                granted.refresh_token.as_bytes(),
                &SecretContext {
                    organization_id: self.org,
                    table: "calendar_connections",
                    column: "refresh_token",
                    row_id: Some(id.as_uuid()),
                },
            )
            .expect("sealed");
        let mut tx = self.tx().await;
        sqlx::query(
            "INSERT INTO calendar_connections (id, organization_id, user_id, provider,
                 provider_account_id, refresh_token, granted_scopes, status, revision,
                 token_version, created_at, updated_at)
             VALUES ($1, $2, $3, 'google', $4, $5, '{}', 'active', 1, 1, now(), now())",
        )
        .bind(id.as_uuid())
        .bind(self.org.as_uuid())
        .bind(user.as_uuid())
        .bind(account)
        .bind(sealed)
        .execute(&mut *tx)
        .await
        .expect("the connection");
        tx.commit().await.expect("commit");
        let day = json!([{ "start": "00:00", "end": "24:00" }]);
        let hours = json!({ "mon": day, "tue": day, "wed": day, "thu": day, "fri": day,
            "sat": day, "sun": day });
        let saved = call(
            &self.app.router,
            "PUT",
            "/v1/me/scheduling-preferences",
            session,
            Some(json!({ "time_zone": "Etc/UTC", "weekly_hours": hours, "daily_cap": 3 })),
        )
        .await;
        assert_eq!(saved.status, 200, "{}", saved.text);
    }

    fn uri(&self, rest: &str) -> String {
        format!("/v1/business-units/{}/{rest}", self.unit.as_uuid())
    }

    async fn staff(&self, method: &str, rest: &str, body: Option<Value>) -> TestResponse {
        call(&self.app.router, method, &self.uri(rest), &self.token, body).await
    }

    /// A one-hour link with the owner, shared, for a new candidate.
    async fn link(&self, email: Option<&str>) -> Link {
        let with = json!({ "interviewer_user_id": self.owner.as_uuid() });
        self.link_with(email, with).await
    }

    /// The same for the interviewer or the pool that `with` names.
    async fn link_with(&self, email: Option<&str>, mut with: Value) -> Link {
        let candidate = testing::insert_candidate(
            &self.app.pool,
            self.org,
            self.unit,
            self.owner,
            "Canary Candidate",
            email.unwrap_or("removed@booking.example"),
            Timestamp::now(),
        )
        .await;
        if email.is_none() {
            self.sql(&format!(
                "UPDATE candidates SET email = NULL, linkedin_url = 'https://www.linkedin.com/in/canary'
                 WHERE id = '{}'",
                candidate.as_uuid()
            ))
            .await;
        }
        let application = testing::pipeline::insert_application(
            &self.app.pool,
            self.org,
            self.unit,
            candidate,
            self.owner,
            Timestamp::now(),
        )
        .await
        .application_id;
        with["title"] = json!("Technical interview");
        with["duration_minutes"] = json!(60);
        let created = self
            .staff(
                "POST",
                &format!("applications/{application}/scheduling-links"),
                Some(with),
            )
            .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let id = created.json()["id"].as_str().unwrap().to_owned();
        let shared = self
            .staff("POST", &format!("scheduling-links/{id}/share"), None)
            .await;
        assert_eq!(shared.status, 200, "{}", shared.text);
        let url = shared.json()["url"].as_str().unwrap().to_owned();
        let token = url.split_once("#token=").expect("a token").1.to_owned();
        Link {
            id,
            candidate: candidate.as_uuid(),
            application,
            token,
        }
    }

    async fn page(
        &self,
        method: &str,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> TestResponse {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Scheduling {token}"));
        if method != "GET" {
            request = request.header("origin", ORIGIN);
        }
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        };
        common::send(&self.app.router, request.expect("a request")).await
    }

    async fn slots(&self, link: &Link, from: Timestamp, to: Timestamp) -> TestResponse {
        let uri = format!("{STATE}/slots?from={from}&to={to}");
        self.page("GET", &uri, &link.token, None).await
    }

    async fn book(&self, link: &Link, start: Timestamp) -> TestResponse {
        let channel = self.page("GET", STATE, &link.token, None).await.json()["reminder_channels"]
            [0]["channel"]
            .clone();
        let body = json!({ "starts_at": start.to_string(), "time_zone": "Europe/Lisbon",
            "reminder_channel": channel });
        self.page("POST", &format!("{STATE}/book"), &link.token, Some(body))
            .await
    }

    /// The booking's ID.
    async fn booked(&self, link: &Link, start: Timestamp) -> String {
        let booked = self.book(link, start).await;
        assert_eq!(booked.status, 200, "{}", booked.text);
        booked.json()["booking"]["id"].as_str().unwrap().to_owned()
    }

    async fn change(&self, link: &Link, what: &str, booking: &str) -> TestResponse {
        let body = json!({ "booking_id": booking });
        self.page("POST", &format!("{STATE}/{what}"), &link.token, Some(body))
            .await
    }

    /// A transaction of the organization, as the application's writes see it.
    async fn tx(&self) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = self.app.pool.begin().await.expect("begin");
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .expect("the organization");
        tx
    }

    async fn sql(&self, sql: &str) {
        let mut tx = self.tx().await;
        sqlx::raw_sql(sql).execute(&mut *tx).await.expect("sql");
        tx.commit().await.expect("commit");
    }

    async fn value(&self, sql: &str) -> String {
        let mut tx = self.tx().await;
        let value = sqlx::query_scalar(&format!("SELECT ({sql})::text"))
            .fetch_one(&mut *tx)
            .await
            .expect("a value");
        tx.commit().await.expect("commit");
        value
    }

    fn free_busy_calls(&self) -> usize {
        self.provider
            .calls()
            .iter()
            .filter(|call| format!("{call:?}").contains("FreeBusy"))
            .count()
    }

    async fn sent(&self) -> Vec<SchedulingMessage> {
        let jobs = self.messages.jobs(&self.app.pool).await;
        jobs.into_iter().map(|job| job.message).collect()
    }

    /// What a change of a booking may write.
    async fn footprint(&self, link: &Link) -> String {
        self.value(&format!(
            "SELECT concat_ws(' ', l.status, l.reschedule_count,
                 (SELECT string_agg(concat_ws('/', status, cancel_reason), ',' ORDER BY booked_at)
                  FROM scheduled_events WHERE link_id = l.id),
                 (SELECT count(*) FROM audit_logs
                  WHERE action IN ('scheduling.cancelled', 'scheduling.rescheduled')),
                 (SELECT count(*) FROM test_scheduling_message_jobs))
             FROM scheduling_links l WHERE l.id = '{}'",
            link.id
        ))
        .await
    }

    /// Past every legal hold, so an erasure runs now and is not only scheduled.
    async fn out_of_hold(&self, link: &Link) {
        self.sql(&format!(
            "UPDATE candidates SET last_activity_at = now() - interval '3 years'
             WHERE id = '{}'",
            link.candidate
        ))
        .await;
    }

    async fn activity(&self, link: &Link) -> String {
        self.value(&format!(
            "SELECT concat_ws(' ', last_activity_at, retention_until) FROM candidates
             WHERE id = '{}'",
            link.candidate
        ))
        .await
    }
}

#[tokio::test]
async fn a_window_over_336_hours_is_refused_before_any_provider_call() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let from = slot(1);
    let longest = from + SignedDuration::from_hours(336);

    let over = world
        .slots(&link, from, longest + SignedDuration::from_secs(1))
        .await;
    assert_eq!(over.status, 422, "{}", over.text);
    for bad in [
        format!("{STATE}/slots"),
        format!("{STATE}/slots?from={from}"),
        format!("{STATE}/slots?from=tomorrow&to={longest}"),
        format!("{STATE}/slots?from={from}&to={from}"),
    ] {
        let refused = world.page("GET", &bad, &link.token, None).await;
        assert_eq!(refused.status, 422, "{bad}: {}", refused.text);
    }
    assert_eq!(world.free_busy_calls(), 0);

    let whole = world.slots(&link, from, longest).await;
    assert_eq!(whole.status, 200, "{}", whole.text);
    assert_eq!(world.free_busy_calls(), 1);
}

#[tokio::test]
async fn slots_leave_out_busy_times_and_cut_the_window() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let start = slot(2);
    let hour = SignedDuration::from_hours(1);
    world.provider.set_busy(
        "owner",
        vec![Interval {
            start,
            end: start + hour,
        }],
    );

    let found = world.slots(&link, start - hour * 2, start + hour * 2).await;
    assert_eq!(found.status, 200, "{}", found.text);
    assert_eq!(found.json()["duration_minutes"], 60);
    let starts: Vec<String> = found.json()["slots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|slot| slot["starts_at"].as_str().unwrap().to_owned())
        .collect();
    // The 15-minute buffer keeps a slot away from the busy hour on both sides.
    assert!(starts.contains(&(start - SignedDuration::from_mins(75)).to_string()));
    assert!(!starts.contains(&(start - hour).to_string()));
    assert!(!starts.contains(&start.to_string()));
    assert!(starts.contains(&(start + SignedDuration::from_mins(75)).to_string()));

    let past = world.slots(&link, slot(-5), slot(-4)).await;
    assert_eq!(past.status, 200, "{}", past.text);
    assert_eq!(past.json()["slots"], json!([]));

    world.provider.fail_next(1, CalendarError::Retryable);
    let down = world.slots(&link, start - hour * 2, start + hour * 2).await;
    assert_eq!(down.status, 503, "{}", down.text);
    assert!(down.text.contains("calendar-unavailable"));
    assert_eq!(down.headers["retry-after"], "30");
}

#[tokio::test]
async fn slot_reads_are_limited_per_link_and_minute() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    for read in 0..30 {
        let found = world.slots(&link, slot(-5), slot(-4)).await;
        assert_eq!(found.status, 200, "read {read}: {}", found.text);
    }
    let limited = world.slots(&link, slot(-5), slot(-4)).await;
    assert_eq!(limited.status, 429, "{}", limited.text);
}

#[tokio::test]
async fn a_booking_answers_the_state_queues_the_write_and_is_no_activity() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let before = world.activity(&link).await;
    let start = slot(2);

    let booked = world.book(&link, start).await;

    assert_eq!(booked.status, 200, "{}", booked.text);
    let state = booked.json();
    assert_eq!(state["status"], "booked");
    assert_eq!(state["booking"]["starts_at"], start.to_string());
    assert_eq!(state["booking"]["time_zone"], "Europe/Lisbon");
    assert_eq!(state["booking"]["reminder_channel"], "email");
    assert_eq!(world.sync.jobs(&world.app.pool).await.len(), 1);
    assert_eq!(world.activity(&link).await, before);

    let again = world.book(&link, slot(3)).await;
    assert_eq!(again.status, 409, "{}", again.text);
    assert!(again.text.contains("link-already-booked"));
    let slots = world.slots(&link, start, slot(3)).await;
    assert_eq!(slots.status, 409, "{}", slots.text);
}

#[tokio::test]
async fn a_booking_body_is_checked() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let good = json!({ "starts_at": slot(2).to_string(), "time_zone": "Europe/Lisbon",
        "reminder_channel": "email" });
    for (member, value, status) in [
        ("starts_at", json!("soon"), 422),
        ("starts_at", json!(slot(-2).to_string()), 422),
        ("time_zone", json!("Mars/Olympus"), 422),
        ("reminder_channel", json!("sms"), 422),
        ("reminder_channel", json!("none"), 422),
        ("reminder_offer", json!("offer"), 422),
    ] {
        let mut body = good.clone();
        body[member] = value;
        let refused = world
            .page("POST", &format!("{STATE}/book"), &link.token, Some(body))
            .await;
        assert_eq!(refused.status, status, "{member}: {}", refused.text);
    }
    assert_eq!(
        world.value("SELECT count(*) FROM scheduled_events").await,
        "0"
    );
}

#[tokio::test]
async fn a_calendar_disconnected_while_free_busy_is_read_is_not_booked() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let mut hold = world.provider.hold_next(Method::FreeBusy);

    let booking = world.book(&link, slot(2));
    let meanwhile = async {
        hold.reached().await;
        world
            .sql("UPDATE calendar_connections SET revision = revision + 1")
            .await;
        hold.release();
    };
    let (refused, ()) = tokio::join!(booking, meanwhile);

    assert_eq!(refused.status, 409, "{}", refused.text);
    assert!(refused.text.contains("slot-unavailable"));
    assert_eq!(
        world.value("SELECT count(*) FROM scheduled_events").await,
        "0"
    );
}

#[tokio::test]
async fn a_reschedule_opens_the_link_again_and_its_retry_changes_nothing() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let booking = world.booked(&link, slot(2)).await;
    let before = world.activity(&link).await;

    let moved = world.change(&link, "reschedule", &booking).await;
    assert_eq!(moved.status, 200, "{}", moved.text);
    assert_eq!(moved.json()["status"], "open");
    assert_eq!(moved.json()["reschedules_left"], 2);
    assert_eq!(world.sent().await, [SchedulingMessage::Rescheduled]);
    let footprint = world.footprint(&link).await;
    assert_eq!(footprint, "open 1 cancelled/rescheduled 1 1");

    let retried = world.change(&link, "reschedule", &booking).await;
    assert_eq!(retried.status, 200, "{}", retried.text);
    assert_eq!(world.footprint(&link).await, footprint);
    assert_eq!(world.activity(&link).await, before);

    world.booked(&link, slot(3)).await;
    let stale = world.change(&link, "cancel", &booking).await;
    assert_eq!(stale.status, 409, "{}", stale.text);
    assert_eq!(stale.json()["type"], "urn:talvoro:problem:booking-changed");
    assert_eq!(stale.json()["scheduling"]["status"], "booked");
    // A second tab that still shows the first booking moves nothing either.
    let footprint = world.footprint(&link).await;
    let stale = world.change(&link, "reschedule", &booking).await;
    assert_eq!(stale.status, 409, "{}", stale.text);
    assert_eq!(stale.json()["type"], "urn:talvoro:problem:booking-changed");
    assert_eq!(stale.json()["scheduling"]["status"], "booked");
    assert_eq!(world.footprint(&link).await, footprint);

    // The third reschedule was the last one.
    world
        .sql("UPDATE scheduling_links SET reschedule_count = 3")
        .await;
    let current = world.page("GET", STATE, &link.token, None).await.json();
    let current = current["booking"]["id"].as_str().unwrap();
    let used_up = world.change(&link, "reschedule", current).await;
    assert_eq!(used_up.status, 409, "{}", used_up.text);
    assert!(used_up.text.contains("scheduling-change-closed"));
}

#[tokio::test]
async fn a_cancel_ends_the_link_and_a_retry_answers_401() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let booking = world.booked(&link, slot(2)).await;

    let cancelled = world.change(&link, "cancel", &booking).await;
    assert_eq!(cancelled.status, 200, "{}", cancelled.text);
    assert_eq!(cancelled.json()["status"], "cancelled");
    assert_eq!(cancelled.json()["booking"], Value::Null);
    assert_eq!(world.sent().await, [SchedulingMessage::Cancelled]);
    let footprint = world.footprint(&link).await;
    assert_eq!(footprint, "cancelled 0 cancelled/candidate 1 1");

    let retried = world.change(&link, "cancel", &booking).await;
    assert_eq!(retried.status, 401, "{}", retried.text);
    assert_eq!(world.footprint(&link).await, footprint);
}

#[tokio::test]
async fn a_started_interview_cannot_be_changed() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let booking = world.booked(&link, slot(2)).await;
    world
        .sql(
            "UPDATE scheduled_events SET
                 starts_at = date_bin('15 minutes', now() - interval '1 hour',
                     timestamptz '2000-01-01Z'),
                 ends_at = date_bin('15 minutes', now(), timestamptz '2000-01-01Z'),
                 blocked_range = tstzrange(
                     date_bin('15 minutes', now() - interval '1 hour', timestamptz '2000-01-01Z'),
                     date_bin('15 minutes', now(), timestamptz '2000-01-01Z'))",
        )
        .await;

    for what in ["reschedule", "cancel"] {
        let closed = world.change(&link, what, &booking).await;
        assert_eq!(closed.status, 409, "{what}: {}", closed.text);
    }
    let staff = world
        .staff(
            "POST",
            &format!("interviews/{booking}/cancel"),
            Some(json!({ "reopen_link": false })),
        )
        .await;
    assert_eq!(staff.status, 409, "{}", staff.text);
    let whole = world
        .staff(
            "POST",
            &format!("scheduling-links/{}/cancel", link.id),
            None,
        )
        .await;
    assert_eq!(whole.status, 409, "{}", whole.text);
}

#[tokio::test]
async fn a_change_that_waits_while_the_email_is_corrected_answers_401() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let booking = world.booked(&link, slot(2)).await;
    let footprint = world.footprint(&link).await;

    for what in ["reschedule", "cancel"] {
        let mut holder = world.tx().await;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *holder)
            .await
            .expect("the holder");
        sqlx::query("SELECT 1 FROM candidates WHERE id = $1 FOR UPDATE")
            .bind(link.candidate)
            .execute(&mut *holder)
            .await
            .expect("the candidate lock");
        // What a correction of the key does to the links sent to it.
        let correction = "UPDATE scheduling_links SET link_version = link_version + 1";
        let mut change = std::pin::pin!(world.change(&link, what, &booking));
        tokio::select! {
            response = &mut change => panic!("the change did not wait: {}", response.text),
            () = testing::until_someone_waits_on(&world.app.pool, pid) => {}
        }
        sqlx::query(correction)
            .execute(&mut *holder)
            .await
            .expect("correct");
        holder.commit().await.expect("commit");
        let refused = change.await;
        assert_eq!(refused.status, 401, "{what}: {}", refused.text);
        assert_eq!(world.footprint(&link).await, footprint);
        world
            .sql("UPDATE scheduling_links SET link_version = link_version - 1")
            .await;
    }
}

#[tokio::test]
async fn every_refused_token_gets_one_body_on_all_six_operations() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let booking = world.booked(&link, slot(2)).await;
    let book = json!({ "starts_at": slot(3).to_string(), "time_zone": "Etc/UTC",
        "reminder_channel": "email" });
    let change = json!({ "booking_id": booking });
    let operations = [
        ("GET", STATE.to_owned(), None),
        (
            "GET",
            format!("{STATE}/slots?from={}&to={}", slot(1), slot(2)),
            None,
        ),
        ("POST", format!("{STATE}/book"), Some(book)),
        ("POST", format!("{STATE}/reschedule"), Some(change.clone())),
        ("POST", format!("{STATE}/cancel"), Some(change)),
        ("GET", format!("{STATE}/calendar.ics"), None),
    ];
    let mut bodies = Vec::new();
    let mut refused = async |token: &str| {
        for (method, uri, body) in &operations {
            let response = world.page(method, uri, token, body.clone()).await;
            assert_eq!(response.status, 401, "{method} {uri}: {}", response.text);
            let mut body = response.json();
            let members = body.as_object_mut().unwrap();
            members.remove("trace_id");
            members.remove("instance");
            bodies.push(body);
        }
    };
    refused("forged").await;
    world
        .sql("UPDATE scheduling_links SET link_version = link_version + 1")
        .await;
    refused(&link.token).await;
    world
        .sql("UPDATE scheduling_links SET link_version = link_version - 1, status = 'expired'")
        .await;
    refused(&link.token).await;
    world
        .sql("UPDATE scheduling_links SET status = 'booked'")
        .await;
    testing::anonymize_candidate(
        &world.app.pool,
        ats_core::ids::CandidateId::from_uuid(link.candidate),
        Timestamp::now(),
    )
    .await;
    refused(&link.token).await;
    assert!(
        bodies.windows(2).all(|pair| pair[0] == pair[1]),
        "{bodies:?}"
    );
}

#[tokio::test]
async fn the_calendar_file_holds_one_event_and_no_credential() {
    let world = World::new().await;
    let link = world.link(None).await;
    let uri = format!("{STATE}/calendar.ics");
    let none = world.page("GET", &uri, &link.token, None).await;
    assert_eq!(none.status, 404, "{}", none.text);

    let booking = world.booked(&link, slot(2)).await;
    world
        .sql("UPDATE scheduled_events SET video_url = 'https://meet.example.test/abc'")
        .await;
    let file = world.page("GET", &uri, &link.token, None).await;

    assert_eq!(file.status, 200, "{}", file.text);
    assert!(file.content_type().starts_with("text/calendar"));
    assert_eq!(file.headers["cache-control"], "no-store");
    assert!(
        file.headers["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );
    let host = ORIGIN.split_once("://").unwrap().1;
    for line in [
        format!("UID:{booking}@{host}"),
        "SUMMARY:Technical interview".to_owned(),
        "URL:https://meet.example.test/abc".to_owned(),
        "TRIGGER:-PT24H".to_owned(),
        "TRIGGER:-PT1H".to_owned(),
    ] {
        assert!(file.text.contains(&line), "{line} in {}", file.text);
    }
    assert_eq!(file.text.matches("BEGIN:VEVENT").count(), 1);
    assert!(!file.text.contains(&link.token));
    assert!(!file.text.contains("booking.example"));
}

#[tokio::test]
async fn a_candidate_without_an_email_changes_and_is_cancelled_without_a_message() {
    let world = World::new().await;
    let link = world.link(None).await;
    let booking = world.booked(&link, slot(2)).await;
    let moved = world.change(&link, "reschedule", &booking).await;
    assert_eq!(moved.status, 200, "{}", moved.text);

    let booking = world.booked(&link, slot(3)).await;
    let cancelled = world
        .staff(
            "POST",
            &format!("interviews/{booking}/cancel"),
            Some(json!({ "reopen_link": false })),
        )
        .await;

    assert_eq!(cancelled.status, 200, "{}", cancelled.text);
    assert_eq!(cancelled.json()["candidate_notified"], false);
    assert_eq!(cancelled.json()["cancel_reason"], "staff");
    assert_eq!(world.sent().await, []);
}

#[tokio::test]
async fn a_staff_cancel_tells_the_candidate_and_may_reopen_the_link() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let booking = world.booked(&link, slot(2)).await;
    let before = world.activity(&link).await;
    let cancel = format!("interviews/{booking}/cancel");
    let reopen = json!({ "reopen_link": true });

    let cancelled = world.staff("POST", &cancel, Some(reopen.clone())).await;

    assert_eq!(cancelled.status, 200, "{}", cancelled.text);
    assert_eq!(cancelled.json()["status"], "cancelled");
    assert_eq!(cancelled.json()["candidate_notified"], true);
    assert_eq!(world.sent().await, [SchedulingMessage::CancelledByTeam]);
    assert_eq!(world.footprint(&link).await, "open 0 cancelled/staff 1 1");
    assert_eq!(world.activity(&link).await, before);
    let twice = world.staff("POST", &cancel, Some(reopen)).await;
    assert_eq!(twice.status, 409, "{}", twice.text);
    let stale = world.change(&link, "cancel", &booking).await;
    assert_eq!(stale.status, 409, "{}", stale.text);

    // A link cancel ends its interview the same way.
    world.booked(&link, slot(3)).await;
    let whole = world
        .staff(
            "POST",
            &format!("scheduling-links/{}/cancel", link.id),
            None,
        )
        .await;
    assert_eq!(whole.status, 200, "{}", whole.text);
    assert_eq!(whole.json()["status"], "cancelled");
    assert_eq!(
        world.footprint(&link).await,
        "cancelled 0 cancelled/staff,cancelled/staff 2 2"
    );
    let listed = world
        .staff(
            "GET",
            &format!("applications/{}/interviews", link.application),
            None,
        )
        .await;
    assert_eq!(listed.json()["items"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn an_interviewer_sees_their_interviews_only_while_they_have_access_to_the_unit() {
    let world = World::new().await;
    let ivy = testing::insert_user(
        &world.app.pool,
        world.org,
        "ivy@booking.example",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &world.app.pool,
        world.org,
        ivy,
        world.unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    let session = session(&world.app, world.org, ivy).await;
    let link = world.link(Some("a@booking.example")).await;
    world.booked(&link, slot(2)).await;
    world
        .sql(&format!(
            "UPDATE scheduled_events SET interviewer_user_id = '{}'",
            ivy.as_uuid()
        ))
        .await;
    let feed = async |query: &str| {
        let uri = format!("/v1/me/interviews{query}");
        call(&world.app.router, "GET", &uri, &session, None).await
    };

    let listed = feed("").await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    assert_eq!(listed.json()["items"].as_array().unwrap().len(), 1);
    let later = feed(&format!("?from={}", slot(3))).await;
    assert_eq!(later.json()["items"], json!([]));
    assert_eq!(feed("?to=soon").await.status, 422);

    let pool = &world.app.pool;
    let unit = testing::create_business_unit(pool, world.org, "second").await;
    let role = BusinessUnitRole::Interviewer;
    testing::insert_membership(pool, world.org, ivy, unit, role).await;
    let second = world.at(world.org, unit, world.owner, world.token.clone());
    let link = second.link(Some("b@booking.example")).await;
    let kept = second.booked(&link, slot(4)).await;
    world
        .sql(&format!(
            "UPDATE scheduled_events SET interviewer_user_id = '{}'",
            ivy.as_uuid()
        ))
        .await;
    assert_eq!(feed("").await.json()["items"].as_array().unwrap().len(), 2);

    world
        .sql(&format!(
            "DELETE FROM business_unit_memberships
             WHERE user_id = '{}' AND business_unit_id = '{}'",
            ivy.as_uuid(),
            world.unit.as_uuid()
        ))
        .await;
    let left = feed("").await.json();
    assert_eq!(left["items"].as_array().unwrap().len(), 1, "{left}");
    assert_eq!(left["items"][0]["id"], kept);
}

impl World {
    /// `interviewer_unavailable` of the one interview of `link`, as staff read it.
    async fn unavailable(&self, link: &Link) -> Value {
        let uri = format!("applications/{}/scheduling-links", link.application);
        let listed = self.staff("GET", &uri, None).await;
        assert_eq!(listed.status, 200, "{}", listed.text);
        listed.json()["items"][0]["events"][0]["interviewer_unavailable"].clone()
    }

    async fn user_call(&self, method: &str, user: UserId, rest: &str) -> TestResponse {
        let uri = format!("/v1/users/{}/{rest}", user.as_uuid());
        call(&self.app.router, method, &uri, &self.token, None).await
    }
}

#[tokio::test]
async fn an_interview_says_when_nobody_can_attend_it() {
    let world = World::new().await;
    let (ivy, _) = world.interviewer("ivy").await;
    let with = json!({ "interviewer_user_id": ivy.as_uuid() });
    let link = world.link_with(Some("a@booking.example"), with).await;
    world.booked(&link, slot(2)).await;
    assert_eq!(world.unavailable(&link).await, json!(false));

    let off = world.user_call("POST", ivy, "deactivate").await;
    assert_eq!(off.status, 200, "{}", off.text);
    assert_eq!(world.unavailable(&link).await, json!(true));
    let on = world.user_call("POST", ivy, "reactivate").await;
    assert_eq!(on.status, 200, "{}", on.text);
    assert_eq!(world.unavailable(&link).await, json!(false));

    world
        .sql(&format!(
            "DELETE FROM business_unit_memberships WHERE user_id = '{}'",
            ivy.as_uuid()
        ))
        .await;
    assert_eq!(world.unavailable(&link).await, json!(true));

    world
        .sql(
            "UPDATE scheduled_events SET starts_at = starts_at - interval '30 days',
                 ends_at = ends_at - interval '30 days',
                 blocked_range = tstzrange(starts_at - interval '30 days',
                     ends_at - interval '30 days')",
        )
        .await;
    assert_eq!(world.unavailable(&link).await, json!(false), "started");
    world
        .sql(
            "UPDATE scheduled_events SET starts_at = starts_at + interval '30 days',
                 ends_at = ends_at + interval '30 days',
                 blocked_range = tstzrange(starts_at + interval '30 days',
                     ends_at + interval '30 days'), status = 'cancelled',
                 cancel_reason = 'staff', cancelled_at = now()",
        )
        .await;
    assert_eq!(world.unavailable(&link).await, json!(false), "cancelled");
}

#[tokio::test]
async fn a_users_coming_interviews_are_listed_across_units_for_the_deactivation() {
    let world = World::new().await;
    let (ivy, ivy_session) = world.interviewer("ivy").await;
    let with = json!({ "interviewer_user_id": ivy.as_uuid() });
    let first = world
        .link_with(Some("a@booking.example"), with.clone())
        .await;
    let later = world.booked(&first, slot(5)).await;

    let pool = &world.app.pool;
    let unit = testing::create_business_unit(pool, world.org, "second").await;
    let role = BusinessUnitRole::Interviewer;
    testing::insert_membership(pool, world.org, ivy, unit, role).await;
    let second = world.at(world.org, unit, world.owner, world.token.clone());
    let link = second.link_with(Some("b@booking.example"), with).await;
    let sooner = second.booked(&link, slot(3)).await;
    // The owner's own interview is not ivy's.
    let other = world.link(Some("c@booking.example")).await;
    world.booked(&other, slot(4)).await;

    let listed = world.user_call("GET", ivy, "interviews").await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    let body = listed.json();
    assert_eq!(body["total"], 2, "{body}");
    assert_eq!(body["items"][0]["id"], sooner);
    assert_eq!(
        body["items"][0]["business_unit"]["id"],
        json!(unit.as_uuid())
    );
    assert_eq!(body["items"][0]["starts_at"], slot(3).to_string());
    assert_eq!(body["items"][0]["application_id"], json!(link.application));
    assert!(body["items"][0]["job_title"].is_string());
    assert_eq!(body["items"][1]["id"], later);
    assert!(!listed.text.contains("Canary"), "no candidate data");

    // 49 more make 51: the list stops at 50 and the count does not.
    world
        .sql(&format!(
            "WITH source AS (SELECT e AS event, l AS link, n,
                     gen_random_uuid() AS link_id
                 FROM scheduled_events e
                 JOIN scheduling_links l ON l.id = e.link_id,
                 generate_series(1, 49) AS n
                 WHERE e.id = '{later}'),
             links AS (INSERT INTO scheduling_links
                 SELECT (jsonb_populate_record(link, jsonb_build_object(
                     'id', link_id, 'status', 'completed'))).* FROM source)
             INSERT INTO scheduled_events
             SELECT (jsonb_populate_record(event, jsonb_build_object(
                 'id', gen_random_uuid(), 'link_id', link_id,
                 'starts_at', (event).starts_at + n * interval '1 day',
                 'ends_at', (event).ends_at + n * interval '1 day',
                 'blocked_range', tstzrange((event).starts_at + n * interval '1 day',
                     (event).ends_at + n * interval '1 day')))).* FROM source"
        ))
        .await;
    let body = world.user_call("GET", ivy, "interviews").await.json();
    assert_eq!(body["total"], 51, "{body}");
    assert_eq!(body["items"].as_array().unwrap().len(), 50);

    let uri = format!("/v1/users/{}/interviews", ivy.as_uuid());
    let own = call(&world.app.router, "GET", &uri, &ivy_session, None).await;
    assert_eq!(own.status, 403, "{}", own.text);
    let unknown = UserId::from_uuid(uuid::Uuid::new_v4());
    let missing = world.user_call("GET", unknown, "interviews").await;
    assert_eq!(missing.status, 404, "{}", missing.text);
    let admin = testing::insert_user(
        pool,
        world.org,
        "admin@booking.example",
        OrgRole::Admin,
        None,
    )
    .await;
    let admin_session = session(&world.app, world.org, admin).await;
    let uri = format!("/v1/users/{}/interviews", world.owner.as_uuid());
    let owners = call(&world.app.router, "GET", &uri, &admin_session, None).await;
    assert_eq!(owners.status, 403, "{}", owners.text);
}

#[tokio::test]
async fn twenty_bookings_of_one_start_over_http_give_one_booking() {
    let world = World::new().await;
    let mut links = Vec::new();
    for n in 0..20 {
        let email = format!("c{n}@booking.example");
        links.push(world.link(Some(&email)).await);
    }
    let start = slot(2);

    let answers =
        futures_util::future::join_all(links.iter().map(|link| world.book(link, start))).await;

    let booked = answers.iter().filter(|answer| answer.status == 200).count();
    let refused = answers
        .iter()
        .filter(|answer| answer.status == 409 && answer.text.contains("slot-unavailable"))
        .count();
    assert_eq!((booked, refused), (1, 19));
    assert_eq!(world.sync.jobs(&world.app.pool).await.len(), 1);
}

#[tokio::test]
async fn erasure_purges_nothing_for_a_cancel_whose_create_never_ran() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let booking = world.booked(&link, slot(2)).await;
    let cancelled = world.change(&link, "cancel", &booking).await;
    assert_eq!(cancelled.status, 200, "{}", cancelled.text);
    world.out_of_hold(&link).await;

    let erased = world
        .staff(
            "POST",
            &format!("candidates/{}/erasure", link.candidate),
            Some(json!({ "confirm": true })),
        )
        .await;

    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_eq!(erased.json()["status"], "completed");
    assert_eq!(
        world
            .value(
                "SELECT concat_ws(' ', sync_operation, calendar_sync,
                     purge_requested_at IS NULL) FROM scheduled_events"
            )
            .await,
        "delete synced t"
    );
    let gone = world.page("GET", STATE, &link.token, None).await;
    assert_eq!(gone.status, 401, "{}", gone.text);
}

/// The title and the name are free text: no audit row of a booking or its changes holds them.
#[tokio::test]
async fn the_audit_rows_of_a_booking_and_its_changes_hold_ids_only() {
    let world = World::new().await;
    let link = world.link(Some("a@booking.example")).await;
    let booking = world.booked(&link, slot(2)).await;
    world.change(&link, "reschedule", &booking).await;
    let booking = world.booked(&link, slot(3)).await;
    world.change(&link, "cancel", &booking).await;

    let rows = world
        .value(
            "SELECT string_agg(action || ' ' || details::text, ';') FROM audit_logs
             WHERE action LIKE 'scheduling.%'",
        )
        .await;
    for action in ["booked", "rescheduled", "cancelled"] {
        assert!(rows.contains(&format!("scheduling.{action}")), "{rows}");
    }
    for canary in [
        "Canary",
        "Technical interview",
        "booking.example",
        &link.token,
    ] {
        assert!(!rows.contains(canary), "{canary} in {rows}");
    }
}

#[tokio::test]
async fn a_link_that_opens_again_can_be_booked_after_its_first_expiry() {
    let world = World::new().await;
    for (n, by_team) in [false, true].into_iter().enumerate() {
        let email = format!("c{n}@booking.example");
        let link = world.link(Some(&email)).await;
        let day = 2 + 2 * i64::try_from(n).expect("small");
        let booking = world.booked(&link, slot(day)).await;
        // A booked link lives by its interview, not by `expires_at`.
        world
            .sql(&format!(
                "UPDATE scheduling_links SET expires_at = now() - interval '1 second'
                 WHERE id = '{}'",
                link.id
            ))
            .await;

        let reopened = if by_team {
            world
                .staff(
                    "POST",
                    &format!("interviews/{booking}/cancel"),
                    Some(json!({ "reopen_link": true })),
                )
                .await
        } else {
            world.change(&link, "reschedule", &booking).await
        };
        assert_eq!(reopened.status, 200, "{}", reopened.text);
        sweep::sweep(&world.app.pool, None, std::time::Duration::from_secs(5))
            .await
            .expect("the sweep");

        world.booked(&link, slot(day + 1)).await;
    }
}

#[tokio::test]
async fn a_pool_offers_every_members_free_time_while_one_calendar_answers() {
    let world = World::new().await;
    let (ana, _) = world.interviewer("ana").await;
    let (ben, _) = world.interviewer("ben").await;
    let pool = world
        .staff(
            "POST",
            "interviewer-pools",
            Some(json!({ "name": "Engineering", "allocation": "round_robin",
                "member_user_ids": [ana.as_uuid(), ben.as_uuid()] })),
        )
        .await;
    assert_eq!(pool.status, 201, "{}", pool.text);
    let with = json!({ "pool_id": pool.json()["id"] });
    let link = world.link_with(Some("a@booking.example"), with).await;
    let hour = SignedDuration::from_hours(1);
    let (first, second) = (slot(2), slot(2) + hour * 4);
    for (account, start) in [("ana", first), ("ben", second)] {
        let busy = Interval {
            start,
            end: start + hour,
        };
        world.provider.set_busy(account, vec![busy]);
    }
    let offered = async || {
        let found = world.slots(&link, first - hour, second + hour).await;
        let starts = found.json()["slots"].as_array().map(|slots| {
            [first, second].map(|at| slots.iter().any(|slot| slot["starts_at"] == at.to_string()))
        });
        (found, starts)
    };

    let (both, starts) = offered().await;
    assert_eq!(both.status, 200, "{}", both.text);
    assert_eq!(starts, Some([true, true]), "{}", both.text);

    // Either call may be the one that fails: only the other member's free time is left.
    world.provider.fail_next(1, CalendarError::Retryable);
    let (one, starts) = offered().await;
    assert_eq!(one.status, 200, "{}", one.text);
    let starts = starts.expect("slots");
    assert_ne!(starts[0], starts[1], "{}", one.text);

    world.provider.fail_next(2, CalendarError::Retryable);
    let (none, _) = offered().await;
    assert_eq!(none.status, 503, "{}", none.text);
    assert!(none.text.contains("calendar-unavailable"));
}

#[tokio::test]
async fn a_link_cannot_change_the_booking_of_another_link_or_organization() {
    let world = World::new().await;
    let other = world.another_organization().await;
    let theirs = other.link(Some("b@other.example")).await;
    let their_booking = other.booked(&theirs, slot(2)).await;
    let link = world.link(Some("a@booking.example")).await;
    world.booked(&link, slot(3)).await;
    let neighbour = world.link(Some("c@booking.example")).await;
    let neighbour_booking = world.booked(&neighbour, slot(4)).await;

    for (owner, target, booking) in [
        (&other, &theirs, &their_booking),
        (&world, &neighbour, &neighbour_booking),
    ] {
        for what in ["reschedule", "cancel"] {
            let before = (owner.footprint(target).await, world.footprint(&link).await);
            let refused = world.change(&link, what, booking).await;
            assert_eq!(refused.status, 409, "{what}: {}", refused.text);
            assert_eq!(
                refused.json()["type"],
                "urn:talvoro:problem:booking-changed"
            );
            let after = (owner.footprint(target).await, world.footprint(&link).await);
            assert_eq!(after, before, "{what}");
        }
    }
}

/// An erasure and a booking that wait for the same candidate run in the order they arrived.
#[tokio::test]
async fn an_erasure_and_a_booking_that_race_leave_no_confirmed_interview() {
    let world = World::new().await;
    for (n, erasure_first) in [true, false].into_iter().enumerate() {
        let email = format!("c{n}@booking.example");
        let link = world.link(Some(&email)).await;
        let day = 2 + i64::try_from(n).expect("small");
        world.out_of_hold(&link).await;
        let mut holder = world.tx().await;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *holder)
            .await
            .expect("the holder");
        sqlx::query("SELECT 1 FROM candidates WHERE id = $1 FOR UPDATE")
            .bind(link.candidate)
            .execute(&mut *holder)
            .await
            .expect("the candidate lock");
        let erasure = async || {
            let uri = format!("candidates/{}/erasure", link.candidate);
            world
                .staff("POST", &uri, Some(json!({ "confirm": true })))
                .await
        };
        let booking = async || world.book(&link, slot(day)).await;
        let release = async |waiters| {
            testing::until_waiters_on(&world.app.pool, pid, waiters).await;
        };

        let (erased, booked) = if erasure_first {
            let later = async {
                release(1).await;
                let booking = booking();
                let commit = async {
                    release(2).await;
                    holder.commit().await.expect("commit");
                };
                tokio::join!(booking, commit).0
            };
            tokio::join!(erasure(), later)
        } else {
            let later = async {
                release(1).await;
                let erasure = erasure();
                let commit = async {
                    release(2).await;
                    holder.commit().await.expect("commit");
                };
                tokio::join!(erasure, commit).0
            };
            let (booked, erased) = tokio::join!(booking(), later);
            (erased, booked)
        };

        assert_eq!(erased.status, 200, "{}", erased.text);
        let events = world
            .value(&format!(
                "SELECT coalesce(string_agg(concat_ws('/', status, cancel_reason), ','), '')
                 FROM scheduled_events WHERE link_id = '{}'",
                link.id
            ))
            .await;
        if erasure_first {
            assert_eq!(booked.status, 401, "{}", booked.text);
            assert_eq!(events, "");
        } else {
            // The answer reads the state after the commit, which the erasure may have reached.
            assert!(
                [200, 401].contains(&booked.status.as_u16()),
                "{}",
                booked.text
            );
            assert_eq!(events, "cancelled/candidate_erased");
        }
    }
}

#[tokio::test]
async fn the_pool_preview_counts_booked_interviews() {
    let world = World::new().await;
    let (ana, _) = world.interviewer("ana").await;
    let pool = world
        .staff(
            "POST",
            "interviewer-pools",
            Some(json!({ "name": "Engineering", "allocation": "round_robin",
                "member_user_ids": [ana.as_uuid()] })),
        )
        .await;
    assert_eq!(pool.status, 201, "{}", pool.text);
    let pool = pool.json()["id"].as_str().unwrap().to_owned();
    let link = world
        .link_with(Some("a@booking.example"), json!({ "pool_id": pool }))
        .await;
    let hour = SignedDuration::from_hours(1);
    let booked = slot(2);
    let (same_day, next_day) = (booked + hour * 4, booked + hour * 24);
    let offered = async || {
        let uri = format!(
            "interviewer-pools/{pool}/availability?from={}&to={}&duration_minutes=60",
            booked - hour,
            next_day + hour
        );
        let found = world.staff("GET", &uri, None).await;
        assert_eq!(found.status, 200, "{}", found.text);
        let found = found.json();
        let slots = found["slots"].as_array().expect("slots");
        [booked, same_day, next_day]
            .map(|at| slots.iter().any(|slot| slot["starts_at"] == at.to_string()))
    };
    assert_eq!(offered().await, [true, true, true]);

    // The calendar write is only queued, so the provider does not report the interview as busy.
    world.booked(&link, booked).await;
    assert_eq!(offered().await, [false, true, true]);

    world
        .sql(&format!(
            "UPDATE scheduling_preferences SET daily_cap = 1 WHERE user_id = '{}'",
            ana.as_uuid()
        ))
        .await;
    assert_eq!(offered().await, [false, false, true]);
}

/// A server on the real configuration, its address, and how to stop it.
async fn serve(
    world: &World,
    extra: &[(&str, String)],
) -> (
    std::net::SocketAddr,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<Result<(), ats_api::app::StartupError>>,
) {
    let test_db = &world.app.test_db;
    let mut config = ApiConfig::from_lookup(|name| match name {
        "IDENTITY_DIGEST_KEY" => Some(testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "OFFER_LINK_KEY" => Some(testing::TEST_OFFER_LINK_KEY.to_owned()),
        // The key that derived the candidate's link: `AuthApp` signs with 32 bytes of 0x43.
        "SCHEDULING_LINK_KEY" => Some("Q0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0NDQ0M".to_owned()),
        "TALENT_SEARCH_CURSOR_KEY" => Some(testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned()),
        "DATABASE_URL" => Some(test_db.url()),
        // The key that sealed the interviewer's calendar credential.
        ats_core::secrets::KEYS_VARIABLE => Some(ats_core::secrets::test_key_entry(1, 0x5a)),
        "PUBLIC_ORIGIN" => Some(ORIGIN.to_owned()),
        _ => extra
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone()),
    })
    .expect("config");
    config.database = test_db.settings();
    let api = PreparedApi::prepare(&config).await.expect("prepare");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(api.serve(listener, async move {
        let _ = stopped.await;
    }));
    (addr, stop, server)
}

/// A server on the real configuration queues both jobs: without the producers the cancel fails.
#[tokio::test]
async fn a_served_instance_queues_the_calendar_write_and_the_message() {
    let world = World::new().await;
    let link = world.link(Some("nia@booking.example")).await;
    let booking = world.booked(&link, slot(2)).await;
    let (addr, stop, server) = serve(&world, &[]).await;

    let cancelled = reqwest::Client::new()
        .post(format!("http://{addr}{STATE}/cancel"))
        .header("authorization", format!("Scheduling {}", link.token))
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .body(json!({ "booking_id": booking }).to_string())
        .send()
        .await
        .expect("an answer");
    let status = cancelled.status().as_u16();
    assert_eq!(status, 200, "{}", cancelled.text().await.expect("a body"));
    for job in [CALENDAR_SYNC_JOB, CONFIRMATION_JOB] {
        let queued: i64 =
            sqlx::query_scalar("SELECT count(*) FROM underway.task WHERE task_queue_name = $1")
                .bind(job)
                .fetch_one(&world.app.pool)
                .await
                .expect("the queue");
        assert!(queued > 0, "{job} was not queued");
    }
    stop.send(()).expect("stop");
    server.await.expect("join").expect("serve");
}

/// The two Google calls of a booking: a token for the interviewer, and no busy time.
async fn google_with_a_free_calendar() -> String {
    let stub = axum::Router::new()
        .route(
            "/token",
            axum::routing::post(async || {
                axum::Json(json!({ "access_token": "access", "expires_in": 3600 }))
            }),
        )
        .route(
            "/calendar/v3/freeBusy",
            axum::routing::post(async || {
                axum::Json(json!({ "calendars": { "primary": { "busy": [] } } }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, stub).await.expect("the stub") });
    url
}

/// Without the producer in `serve`, the booking on the served instance fails.
#[tokio::test]
async fn a_served_instance_queues_the_reminders_of_a_booking() {
    let world = World::new().await;
    let link = world.link(Some("nia@booking.example")).await;
    let state = world.page("GET", STATE, &link.token, None).await.json();
    let body = json!({ "starts_at": slot(3).to_string(), "time_zone": "Europe/Lisbon",
        "reminder_channel": state["reminder_channels"][0]["channel"] });
    let google = google_with_a_free_calendar().await;
    let (addr, stop, server) = serve(
        &world,
        &[
            ("GOOGLE_OAUTH_CLIENT_ID", "client".to_owned()),
            ("GOOGLE_OAUTH_CLIENT_SECRET", "secret".to_owned()),
            ("GOOGLE_OAUTH_BASE_URL", google.clone()),
            ("GOOGLE_CALENDAR_BASE_URL", google),
        ],
    )
    .await;

    let booked = reqwest::Client::new()
        .post(format!("http://{addr}{STATE}/book"))
        .header("authorization", format!("Scheduling {}", link.token))
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .expect("an answer");
    let status = booked.status().as_u16();
    assert_eq!(status, 200, "{}", booked.text().await.expect("a body"));
    let queued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM underway.task WHERE task_queue_name = $1")
            .bind(REMINDER_JOB)
            .fetch_one(&world.app.pool)
            .await
            .expect("the queue");
    assert!(queued > 0, "{REMINDER_JOB} was not queued");
    stop.send(()).expect("stop");
    server.await.expect("join").expect("serve");
}
