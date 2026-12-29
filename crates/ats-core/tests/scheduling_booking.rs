//! The booking tables and the verification of a booking link (interview scheduling spec §5.5 to
//! §5.7 and §7.5, ADR 0023 A4 and A5) on a real PostgreSQL 17 database.

use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::auth::api_keys::Guard;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, OrganizationId, SchedulingLinkId, UserId};
use ats_core::portal::sessions;
use ats_core::privacy::ExportAudience;
use ats_core::privacy::audit::{Actor, CalendarDisconnectedBy};
use ats_core::privacy::registry::{CandidateRef, PROVIDERS};
use ats_core::scheduling::booking::link::{LinkToken, SchedulingLinkKey};
use ats_core::scheduling::booking::{self, access, sweep};
use ats_core::scheduling::connections::{self, CalendarProviders};
use ats_core::testing::pipeline::{PipelineApplicationFixture, insert_application};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

struct World {
    _database: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    interviewers: [UserId; 2],
    applications: [PipelineApplicationFixture; 2],
}

async fn world() -> World {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let at: Timestamp = "2026-06-01T09:00:00Z".parse().unwrap();
    let (org, unit) = testing::create_organization(&pool, "booking").await;
    let mut interviewers = Vec::new();
    for email in ["ana@example.test", "bia@example.test"] {
        interviewers.push(testing::insert_user(&pool, org, email, OrgRole::Owner, None).await);
    }
    let mut applications = Vec::new();
    for email in ["c1@example.test", "c2@example.test"] {
        let candidate = testing::insert_candidate(
            &pool,
            org,
            unit,
            interviewers[0],
            "Example Candidate",
            email,
            at,
        )
        .await;
        applications
            .push(insert_application(&pool, org, unit, candidate, interviewers[0], at).await);
    }
    World {
        _database: database,
        pool,
        org,
        unit,
        interviewers: interviewers.try_into().unwrap(),
        applications: applications.try_into().ok().unwrap(),
    }
}

async fn begin(world: &World) -> Transaction<'static, Postgres> {
    let mut tx = world.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

/// Runs `sql` in its own transaction of the organization, and returns the name of the
/// constraint that refused it.
async fn run(world: &World, sql: &str) -> Result<(), String> {
    let mut tx = begin(world).await;
    match sqlx::raw_sql(sql).execute(&mut *tx).await {
        Ok(_) => {
            tx.commit().await.unwrap();
            Ok(())
        }
        Err(error) => Err(error
            .as_database_error()
            .and_then(|error| error.constraint())
            .unwrap_or_else(|| panic!("{error}"))
            .to_owned()),
    }
}

impl World {
    fn link_sql(&self, id: Uuid, application: usize) -> String {
        let fixture = &self.applications[application];
        format!(
            "INSERT INTO scheduling_links
                (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
                 stage_id, interviewer_user_id, title, duration_minutes, status, expires_at,
                 invitation_channel, invitation_delivery, created_by, created_at, updated_at)
             VALUES ('{id}', '{}', '{}', '{}', '{}', '{}', '{}', '{}', 'Interview', 60, 'open',
                     '2026-06-08T09:00:00Z', 'email', 'pending', '{{}}', now(), now())",
            self.org.as_uuid(),
            self.unit.as_uuid(),
            fixture.job_id,
            fixture.application_id,
            fixture.candidate_id.as_uuid(),
            fixture.interview_stage_id,
            self.interviewers[0].as_uuid(),
        )
    }

    async fn link(&self, application: usize) -> Uuid {
        let id = Uuid::new_v4();
        run(self, &self.link_sql(id, application)).await.unwrap();
        id
    }

    /// A confirmed one-hour event from `hour`:00 with a 15-minute buffer.
    fn event_sql(
        &self,
        link: Uuid,
        application: usize,
        interviewer: usize,
        account: &str,
        hour: u8,
    ) -> String {
        let fixture = &self.applications[application];
        let next = hour + 1;
        format!(
            "INSERT INTO scheduled_events
                (id, organization_id, business_unit_id, job_id, application_id, link_id,
                 candidate_id, interviewer_user_id, provider, provider_account_id, starts_at,
                 ends_at, blocked_range, interviewer_time_zone, candidate_time_zone, status,
                 calendar_sync, sync_operation, reminder_channel, confirmation_delivery,
                 booked_at)
             VALUES (gen_random_uuid(), '{}', '{}', '{}', '{}', '{link}', '{}', '{}', 'google',
                     '{account}', '2026-06-02T{hour:02}:00:00Z', '2026-06-02T{next:02}:00:00Z',
                     '[2026-06-02T{hour:02}:00:00Z,2026-06-02T{next:02}:15:00Z)', 'Etc/UTC',
                     'Etc/UTC', 'confirmed', 'pending', 'create', 'email', 'pending', now())",
            self.org.as_uuid(),
            self.unit.as_uuid(),
            fixture.job_id,
            fixture.application_id,
            fixture.candidate_id.as_uuid(),
            self.interviewers[interviewer].as_uuid(),
        )
    }
}

const CANCEL: &str = "UPDATE scheduled_events
     SET status = 'cancelled', cancel_reason = 'staff', cancelled_at = now()";

#[tokio::test]
async fn one_interviewer_holds_no_two_confirmed_events_at_one_instant() {
    let world = world().await;
    let (first, second) = (world.link(0).await, world.link(1).await);
    run(&world, &world.event_sql(first, 0, 0, "account-1", 10))
        .await
        .unwrap();
    // 11:00 is inside the buffer of the first; another account, so only the person collides.
    let overlapping = world.event_sql(second, 1, 0, "account-2", 11);
    assert_eq!(
        run(&world, &overlapping).await.unwrap_err(),
        "scheduled_events_interviewer_overlap"
    );
    run(&world, CANCEL).await.unwrap();
    run(&world, &overlapping).await.unwrap();
}

#[tokio::test]
async fn one_real_calendar_holds_no_two_confirmed_events_at_one_instant() {
    let world = world().await;
    let (first, second) = (world.link(0).await, world.link(1).await);
    run(&world, &world.event_sql(first, 0, 0, "account-1", 10))
        .await
        .unwrap();
    let same_account = world.event_sql(second, 1, 1, "account-1", 11);
    assert_eq!(
        run(&world, &same_account).await.unwrap_err(),
        "scheduled_events_calendar_overlap"
    );
    run(&world, CANCEL).await.unwrap();
    run(&world, &same_account).await.unwrap();
}

#[tokio::test]
async fn one_link_has_one_live_booking_and_one_application_stage_one_open_link() {
    let world = world().await;
    let link = world.link(0).await;
    assert_eq!(
        run(&world, &world.link_sql(Uuid::new_v4(), 0))
            .await
            .unwrap_err(),
        "scheduling_links_open_stage_idx"
    );
    run(&world, &world.event_sql(link, 0, 0, "account-1", 10))
        .await
        .unwrap();
    assert_eq!(
        run(&world, &world.event_sql(link, 0, 1, "account-2", 14))
            .await
            .unwrap_err(),
        "scheduled_events_live_link_idx"
    );
    run(
        &world,
        "UPDATE scheduling_links SET status = 'cancelled', cancel_reason = 'staff'",
    )
    .await
    .unwrap();
    world.link(0).await;
}

#[tokio::test]
async fn an_event_names_its_links_application() {
    let world = world().await;
    let link = world.link(0).await;
    let refused = run(&world, &world.event_sql(link, 1, 0, "account-1", 10))
        .await
        .unwrap_err();
    assert_eq!(refused, "scheduled_events_link_of_application");
}

#[tokio::test]
async fn a_link_names_its_applications_candidate() {
    let world = world().await;
    let application = &world.applications[0];
    let other_candidate = world.applications[1].candidate_id.as_uuid().to_string();
    let wrong = world.link_sql(Uuid::new_v4(), 0).replace(
        &application.candidate_id.as_uuid().to_string(),
        &other_candidate,
    );
    assert_eq!(
        run(&world, &wrong).await.unwrap_err(),
        "scheduling_links_candidate_of_application"
    );
}

/// The published contract and the stored value use one word for each member of a closed set.
#[test]
fn every_closed_set_publishes_its_stored_words() {
    macro_rules! check {
        ($($set:ident),+) => {$({
            let stored: Vec<&str> = booking::$set::ALL.iter().map(|word| word.as_str()).collect();
            let schema = serde_json::to_value(
                <booking::$set as utoipa::PartialSchema>::schema(),
            )
            .unwrap();
            assert_eq!(schema["enum"], serde_json::json!(stored), stringify!($set));
            let wire = serde_json::to_value(booking::$set::ALL).unwrap();
            assert_eq!(wire, serde_json::json!(stored), stringify!($set));
        })+};
    }
    check!(
        SchedulingLinkStatus,
        SchedulingLinkCancelReason,
        InvitationChannel,
        InvitationDelivery,
        ScheduledEventStatus,
        ScheduledEventCancelReason,
        CalendarSync,
        CalendarSyncOperation,
        CalendarSyncReason,
        ReminderChannel,
        ConfirmationChannel,
        ConfirmationDelivery,
        ReminderRecipient,
        ReminderOffset,
        ReminderStatus,
        ReminderOutcome
    );
}

#[tokio::test]
async fn closed_sets_and_paired_columns_are_checked() {
    let world = world().await;
    let link = world.link(0).await;
    run(&world, &world.event_sql(link, 0, 0, "account-1", 10))
        .await
        .unwrap();
    for change in [
        "UPDATE scheduling_links SET status = 'cancelled'",
        "UPDATE scheduling_links SET pool_id = gen_random_uuid()",
        "UPDATE scheduling_links SET duration_minutes = 20",
        "UPDATE scheduling_links SET invitation_channel = 'none'",
        "UPDATE scheduled_events SET provider = 'fake'",
        "UPDATE scheduled_events SET status = 'cancelled'",
        "UPDATE scheduled_events SET starts_at = starts_at + interval '1 minute'",
        "UPDATE scheduled_events SET calendar_sync = 'failed'",
        "UPDATE scheduled_events SET calendar_sync_reason = 'conflict'",
        "UPDATE scheduled_events SET confirmation_channel = 'email'",
        "UPDATE scheduled_events SET video_url = 'http://meet.example.test/a'",
        "UPDATE scheduled_events SET reminder_destination = decode(repeat('00', 32), 'hex')",
    ] {
        assert!(run(&world, change).await.is_err(), "{change}");
    }
}

#[tokio::test]
async fn another_organization_sees_no_row() {
    let world = world().await;
    let link = world.link(0).await;
    run(&world, &world.event_sql(link, 0, 0, "account-1", 10))
        .await
        .unwrap();
    let (other, _) = testing::create_organization(&world.pool, "elsewhere").await;
    let mut tx = world.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(other.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let visible: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM scheduling_links)
              + (SELECT count(*) FROM scheduled_events)",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(visible, 0);
}

fn key() -> SchedulingLinkKey {
    SchedulingLinkKey::new([7; 32])
}

fn token(link: Uuid, link_version: i32) -> String {
    LinkToken {
        link_id: SchedulingLinkId::from_uuid(link),
        link_version,
    }
    .token(&key())
}

/// A link that expires in a day, whatever the date of the run.
async fn open_link(world: &World) -> Uuid {
    let link = world.link(0).await;
    run(
        world,
        "UPDATE scheduling_links SET expires_at = now() + interval '1 day'",
    )
    .await
    .unwrap();
    link
}

async fn reaches(world: &World, token: &str) -> bool {
    access::verify(&world.pool, &key(), token)
        .await
        .unwrap()
        .is_some()
}

#[tokio::test]
async fn a_working_token_reaches_its_one_link() {
    let world = world().await;
    let link = open_link(&world).await;
    let context = access::verify(&world.pool, &key(), &token(link, 1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(context.organization(), world.org);
    assert_eq!(context.unit(), world.unit);
    assert_eq!(context.link(), SchedulingLinkId::from_uuid(link));
    assert_eq!(context.link_version(), 1);
}

#[tokio::test]
async fn every_token_that_does_not_work_is_refused_alike() {
    let world = world().await;
    let link = open_link(&world).await;
    let working = token(link, 1);
    assert!(!reaches(&world, &token(Uuid::new_v4(), 1)).await, "unknown");
    assert!(!reaches(&world, "not-a-token").await, "malformed");
    assert!(!reaches(&world, &token(link, 2)).await, "another version");
    // Each change is made to the working link and undone.
    for (change, undo) in [
        (
            "UPDATE scheduling_links SET link_version = 2",
            "UPDATE scheduling_links SET link_version = 1",
        ),
        (
            "UPDATE scheduling_links SET status = 'cancelled', cancel_reason = 'staff'",
            "UPDATE scheduling_links SET status = 'open', cancel_reason = NULL",
        ),
        (
            "UPDATE scheduling_links SET status = 'expired'",
            "UPDATE scheduling_links SET status = 'open'",
        ),
        (
            "UPDATE scheduling_links SET status = 'completed'",
            "UPDATE scheduling_links SET status = 'open'",
        ),
        (
            "UPDATE scheduling_links SET expires_at = now() - interval '1 second'",
            "UPDATE scheduling_links SET expires_at = now() + interval '1 day'",
        ),
    ] {
        run(&world, change).await.unwrap();
        assert!(!reaches(&world, &working).await, "{change}");
        run(&world, undo).await.unwrap();
        assert!(reaches(&world, &working).await, "{undo}");
    }
    // Erasure has no way back.
    run(
        &world,
        "UPDATE candidates SET anonymized_at = now(), full_name = NULL, email = NULL",
    )
    .await
    .unwrap();
    assert!(!reaches(&world, &working).await, "erased");
}

#[tokio::test]
async fn a_booked_link_works_until_a_day_after_its_interview() {
    let world = world().await;
    let link = open_link(&world).await;
    run(&world, &world.event_sql(link, 0, 0, "account-1", 10))
        .await
        .unwrap();
    // Booked: the expiry of the open link no longer counts.
    run(
        &world,
        "UPDATE scheduling_links SET status = 'booked', expires_at = now() - interval '1 day'",
    )
    .await
    .unwrap();
    // The interview ends on a quarter hour 23 to 24 hours ago, then 24 to 25.
    for (hours_ago, works) in [(23, true), (25, false)] {
        run(
            &world,
            &format!(
                "WITH moved AS (
                     SELECT date_bin('15 minutes', now() - interval '{hours_ago} hours 30 minutes',
                                     TIMESTAMPTZ '2000-01-01Z') AS ends)
                 UPDATE scheduled_events
                 SET starts_at = ends - interval '1 hour', ends_at = ends,
                     blocked_range = tstzrange(ends - interval '1 hour', ends)
                 FROM moved"
            ),
        )
        .await
        .unwrap();
        assert_eq!(reaches(&world, &token(link, 1)).await, works, "{hours_ago}");
    }
    run(&world, CANCEL).await.unwrap();
    assert!(!reaches(&world, &token(link, 1)).await, "no booking left");
}

#[tokio::test]
async fn a_forged_token_is_refused_without_a_database() {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_millis(1))
        .connect_lazy("postgres://nobody@127.0.0.1:1/nothing")
        .unwrap();
    let forged = LinkToken {
        link_id: SchedulingLinkId::new(),
        link_version: 1,
    }
    .token(&SchedulingLinkKey::new([8; 32]));
    assert_eq!(access::verify(&pool, &key(), &forged).await.unwrap(), None);
    // The same pool fails once a token passes its MAC.
    assert!(
        access::verify(&pool, &key(), &token(Uuid::new_v4(), 1))
            .await
            .is_err()
    );
}

/// The candidate's own portal session, which an export is made for.
async fn portal_audience(world: &World, candidate: &CandidateRef) -> ExportAudience {
    let (_, token) = testing::insert_portal_session(
        &world.pool,
        world.org,
        world.unit,
        candidate.candidate_id,
        "c1@example.test",
        candidate.at,
    )
    .await;
    let clock = ManualClock::new(candidate.at);
    let principal = sessions::authenticate(&world.pool, &testing::digest_keys(), &token, &clock)
        .await
        .unwrap()
        .unwrap();
    ExportAudience::Candidate(principal)
}

#[tokio::test]
async fn export_lists_the_interviews_and_erasure_ends_them() {
    let world = world().await;
    let link = open_link(&world).await;
    run(&world, &world.event_sql(link, 0, 0, "account-1", 10))
        .await
        .unwrap();
    let other = world.link(1).await;
    run(&world, &world.event_sql(other, 1, 1, "account-2", 14))
        .await
        .unwrap();
    for change in [
        "UPDATE scheduling_links SET status = 'booked'",
        "UPDATE scheduled_events
         SET calendar_sync = 'synced', provider_event_id = 'provider-1'",
        "INSERT INTO scheduled_event_reminders
            (id, organization_id, business_unit_id, event_id, recipient, offset_kind, channel,
             due_at, status, sent_at)
         SELECT gen_random_uuid(), organization_id, business_unit_id, id, 'candidate', kind,
                'email', starts_at, state, CASE WHEN state = 'sent' THEN starts_at END
         FROM scheduled_events,
              (VALUES ('24h', 'sent'), ('1h', 'pending')) AS r (kind, state)",
    ] {
        run(&world, change).await.unwrap();
    }
    let candidate = CandidateRef {
        business_unit_id: world.unit,
        candidate_id: world.applications[0].candidate_id,
        // Before the interview of the event ends.
        at: "2026-06-02T09:00:00Z".parse().unwrap(),
    };
    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"scheduling_links"))
        .unwrap();
    let audience = portal_audience(&world, &candidate).await;

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let section = provider
        .export(&mut tx, &candidate, &audience, &Default::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let interviews = section["interviews"].as_array().unwrap();
    assert_eq!(interviews.len(), 1, "only this candidate's");
    assert_eq!(interviews[0]["title"], "Interview");
    let event = &interviews[0]["events"][0];
    assert_eq!(event["starts_at"], "2026-06-02T10:00:00Z");
    assert_eq!(event["time_zone"], "Etc/UTC");
    assert_eq!(event["reminders_sent"].as_array().unwrap().len(), 1);

    let others = testing::snapshot(&world.pool, "scheduling_links").await;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    provider
        .erase(&mut tx, &candidate, &Default::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_ne!(
        testing::snapshot(&world.pool, "scheduling_links").await,
        others
    );
    let rows: Vec<String> = {
        let mut tx = begin(&world).await;
        sqlx::query_scalar(
            "SELECT concat_ws('|', l.status, l.cancel_reason, l.title, e.status, e.cancel_reason,
                    e.candidate_time_zone, e.calendar_sync, e.sync_operation, e.sync_generation,
                    (e.purge_requested_at IS NOT NULL)::text,
                    (SELECT string_agg(r.status, ',' ORDER BY r.offset_kind)
                     FROM scheduled_event_reminders r WHERE r.event_id = e.id))
             FROM scheduling_links l JOIN scheduled_events e ON e.link_id = l.id
             ORDER BY e.starts_at",
        )
        .fetch_all(&mut *tx)
        .await
        .unwrap()
    };
    assert_eq!(
        rows,
        [
            "cancelled|candidate_erased|cancelled|candidate_erased|pending|purge|2|true|skipped,sent",
            "booked|Interview|confirmed|Etc/UTC|synced|create|1|false|pending,sent",
        ]
    );
}

#[tokio::test]
async fn erasure_purges_every_event_a_provider_may_hold() {
    let world = world().await;
    // One event per link; only one link of an application and stage is open at a time.
    for hour in [6, 10, 12, 14] {
        let link = world.link(0).await;
        run(&world, &world.event_sql(link, 0, 0, "account-1", hour))
            .await
            .unwrap();
        run(&world, "UPDATE scheduling_links SET status = 'completed'")
            .await
            .unwrap();
    }
    let at_hour = |hour: u8| format!("WHERE starts_at = '2026-06-02T{hour:02}:00:00Z'");
    // Ended before the erasure, and written to the calendar.
    run(
        &world,
        &format!(
            "UPDATE scheduled_events SET calendar_sync = 'synced', provider_event_id = 'past' {}",
            at_hour(6)
        ),
    )
    .await
    .unwrap();
    // The event at 10:00 stays as booked: never attempted. The one at 12:00 is cancelled, and
    // its delete ran and is done.
    run(
        &world,
        &format!(
            "{CANCEL}, sync_operation = 'delete', calendar_sync = 'synced', sync_generation = 2,
             sync_attempts = 1 {}",
            at_hour(12)
        ),
    )
    .await
    .unwrap();
    // A create that was queued again: an earlier attempt may have reached the provider.
    run(
        &world,
        &format!(
            "UPDATE scheduled_events SET sync_generation = 2 {}",
            at_hour(14)
        ),
    )
    .await
    .unwrap();

    let candidate = CandidateRef {
        business_unit_id: world.unit,
        candidate_id: world.applications[0].candidate_id,
        at: "2026-06-02T09:00:00Z".parse().unwrap(),
    };
    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"scheduled_events"))
        .unwrap();
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    provider
        .erase(&mut tx, &candidate, &Default::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = begin(&world).await;
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT concat_ws('|', status, cancel_reason, sync_operation, calendar_sync,
                (purge_requested_at IS NOT NULL)::text)
         FROM scheduled_events ORDER BY starts_at",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            "confirmed|purge|pending|true",
            "cancelled|candidate_erased|delete|synced|false",
            "cancelled|staff|purge|pending|true",
            "cancelled|candidate_erased|purge|pending|true",
        ]
    );
}

/// A transaction that holds the rows of `table` it locks, and its backend.
async fn holding(world: &World, table: &str, id: Uuid) -> (Transaction<'static, Postgres>, i32) {
    let mut tx = begin(world).await;
    lock_row(&mut tx, table, id).await;
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    (tx, pid)
}

async fn lock_row(tx: &mut Transaction<'static, Postgres>, table: &str, id: Uuid) {
    let sql = format!("SELECT id FROM {table} WHERE id = '{id}' FOR UPDATE");
    sqlx::query(&sql).execute(&mut **tx).await.unwrap();
}

/// Two IDs, lower first. The tests store the higher one first, so an unordered statement
/// locks it first.
const LOW: Uuid = Uuid::from_u128(1);
const HIGH: Uuid = Uuid::from_u128(2);

/// Erasure locks a candidate's events by ascending ID (ADR 0023 A4), so a removal that clears
/// `connection_id` in another order deadlocks with it.
#[tokio::test]
async fn a_removed_connection_locks_its_events_in_id_order() {
    let world = world().await;
    let interviewer = world.interviewers[0];
    let connection = Uuid::new_v4();
    run(
        &world,
        &format!(
            "INSERT INTO calendar_connections (id, organization_id, user_id, provider,
                 provider_account_id, refresh_token, granted_scopes, status, revision,
                 token_version, created_at, updated_at)
             VALUES ('{connection}', '{}', '{}', 'google', 'account-1', '\\x00', '{{}}',
                 'active', 1, 1, now(), now())",
            world.org.as_uuid(),
            interviewer.as_uuid(),
        ),
    )
    .await
    .unwrap();
    for (id, hour) in [(HIGH, 10), (LOW, 12)] {
        let link = world.link(0).await;
        let event = world
            .event_sql(link, 0, 0, "account-1", hour)
            .replace("gen_random_uuid()", &format!("'{id}'"));
        run(&world, &event).await.unwrap();
        run(&world, "UPDATE scheduling_links SET status = 'completed'")
            .await
            .unwrap();
    }
    run(
        &world,
        &format!("UPDATE scheduled_events SET connection_id = '{connection}'"),
    )
    .await
    .unwrap();

    let (mut holder, pid) = holding(&world, "scheduled_events", LOW).await;
    let pool = world.pool.clone();
    let org = world.org;
    let mut removal = tokio::spawn(async move {
        let providers = CalendarProviders::default();
        let clock = ManualClock::new(Timestamp::now());
        let context = connections::Context {
            pool: &pool,
            providers: &providers,
            keys: None,
            guard: Guard {
                clock: &clock,
                lock_timeout: Duration::from_secs(30),
            },
            trace_id: None,
        };
        let mut tx = testing::tenant_tx(&pool, org).await;
        connections::remove(
            &mut tx,
            context,
            interviewer,
            Actor::User(interviewer),
            CalendarDisconnectedBy::User,
        )
        .await
        .map(drop)?;
        tx.commit().await
    });
    testing::until_waiters_on_or_done(&world.pool, pid, 1, &mut removal).await;

    lock_row(&mut holder, "scheduled_events", HIGH).await;
    holder.commit().await.unwrap();

    removal.await.unwrap().expect("removed");
}

/// The sweep never waits for a link another write holds, and takes it on its next run.
#[tokio::test]
async fn the_sweep_passes_over_a_held_link() {
    for (ended, open_or_booked) in [("expired", "open"), ("completed", "booked")] {
        let world = world().await;
        for (id, application) in [(HIGH, 0), (LOW, 1)] {
            run(&world, &world.link_sql(id, application)).await.unwrap();
            if open_or_booked == "booked" {
                let event = world.event_sql(
                    id,
                    application,
                    application,
                    "account",
                    10 + 2 * application as u8,
                );
                run(&world, &event).await.unwrap();
            }
        }
        run(
            &world,
            &format!(
                "UPDATE scheduling_links
                 SET status = '{open_or_booked}', expires_at = now() - interval '1 minute'"
            ),
        )
        .await
        .unwrap();
        let status = async |id: Uuid| -> String {
            let sql = format!("SELECT status FROM scheduling_links WHERE id = '{id}'");
            testing::system_scalar(&world.pool, &sql)
                .await
                .expect("a status")
        };

        let (holder, _) = holding(&world, "scheduling_links", LOW).await;
        sweep::sweep(&world.pool, None, Duration::from_secs(5))
            .await
            .expect("no wait");
        assert_eq!(status(HIGH).await, ended);
        assert_eq!(status(LOW).await, open_or_booked);
        holder.commit().await.unwrap();

        sweep::sweep(&world.pool, None, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(status(LOW).await, ended);
    }
}
