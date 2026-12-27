//! The booking tables (interview scheduling spec §5.5 to §5.7, ADR 0023 A4) on a real PostgreSQL
//! 17 database.

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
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
