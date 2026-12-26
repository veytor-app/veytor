//! The `llm.purge_rate_windows` job deletes expired LLM rate windows, sessions, and login
//! throttling windows on a real PostgreSQL 17 queue, and `Workers::start` records its schedule.

mod common;

use std::sync::Arc;

use ats_core::ai::usage::rate_window;
use ats_core::ai::{ManualClock, PgUsageStore, UsageStore};
use ats_core::auth::SessionSettings;
use ats_core::auth::bootstrap::{BootstrapInput, bootstrap};
use ats_core::auth::password::Argon2Passwords;
use ats_core::auth::sign_in::{SignInAttempt, SignInService};
use ats_core::db;
use ats_core::secret::Secret;
use ats_core::testing::{self, TestDatabase};
use ats_workers::{
    PURGE_RATE_WINDOWS_JOB, PURGE_RATE_WINDOWS_SCHEDULE, PurgeExpiredFailed, PurgeRateWindows,
    Workers, purge_expired,
};
use jiff::Timestamp;
use sqlx::PgPool;
use sqlx::postgres::PgListener;

const DONE_CHANNEL: &str = "talvoro_test_task_done";

/// Notifies `DONE_CHANNEL` when a task reaches a terminal state, so the test waits on the
/// queue's committed state instead of a timer.
const DONE_TRIGGER: &str = r#"
CREATE FUNCTION public.test_task_done() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_notify('talvoro_test_task_done', NEW.task_queue_name || ':' || NEW.state::text);
  RETURN NEW;
END $$;
CREATE TRIGGER test_task_done AFTER UPDATE OF state ON underway.task
  FOR EACH ROW WHEN (NEW.state IN ('succeeded', 'failed', 'cancelled'))
  EXECUTE FUNCTION public.test_task_done();
"#;

#[tokio::test]
async fn the_purge_job_deletes_windows_before_the_current_minute() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    sqlx::raw_sql(DONE_TRIGGER)
        .execute(&pool)
        .await
        .expect("install the completion trigger");
    let mut done = PgListener::connect_with(&pool).await.expect("listener");
    done.listen(DONE_CHANNEL).await.expect("listen");

    let now: Timestamp = "2026-11-30T10:15:30Z".parse().unwrap();
    let store = PgUsageStore::new(pool.clone());
    let org = ats_core::testing::any_organization(&pool).await.as_uuid();
    let (current, _) = rate_window(now);
    for minute in ["2026-11-30T09:00:00Z", "2026-11-30T10:14:00Z"] {
        assert!(
            store
                .take_rate_slot(org, minute.parse().unwrap(), 5)
                .await
                .unwrap()
        );
    }
    assert!(store.take_rate_slot(org, current, 5).await.unwrap());

    let workers = Workers::start_with_clock(
        pool.clone(),
        ats_core::testing::digest_keys(),
        Arc::new(ManualClock::new(now)),
    )
    .await
    .expect("start workers");
    let scheduled: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task_schedule WHERE task_queue_name = $1",
    )
    .bind(PURGE_RATE_WINDOWS_JOB)
    .fetch_one(&pool)
    .await
    .expect("read the schedule");
    assert_eq!(scheduled, 1, "{PURGE_RATE_WINDOWS_SCHEDULE} is recorded");

    workers
        .purge_rate_windows()
        .enqueue(&PurgeRateWindows {})
        .await
        .expect("enqueue");
    let done = common::done_of(&mut done, PURGE_RATE_WINDOWS_JOB).await;
    assert_eq!(done, format!("{PURGE_RATE_WINDOWS_JOB}:succeeded"));

    let left: Vec<f64> =
        sqlx::query_scalar("SELECT extract(epoch FROM window_start)::float8 FROM llm_rate_windows")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(left, vec![current.as_second() as f64]);

    workers
        .shutdown()
        .await
        .expect("workers stop without error");
    pool.close().await;
}

const PASSWORD: &str = "correct horse battery staple";

fn at(time: &str) -> Timestamp {
    format!("2026-11-30T{time}Z").parse().unwrap()
}

/// One sign-in attempt for the `acme` organization from one IP, at `time`.
async fn sign_in(pool: &PgPool, email: &str, password: &str, time: &str) -> bool {
    SignInService::new(
        pool.clone(),
        Arc::new(Argon2Passwords::new()),
        SessionSettings::default(),
    )
    .sign_in(
        SignInAttempt {
            organization_slug: "acme".to_owned(),
            email: email.to_owned(),
            password: Secret::new(password.to_owned()),
            client_ip: "192.0.2.1".parse().unwrap(),
        },
        at(time),
    )
    .await
    .is_ok()
}

/// Creates `acme` and, through sign-in, two sessions and two throttling windows:
/// - a session created at 10:00, idle-expired at 22:00, and one created at 22:20;
/// - failures for an unknown email at 10:00 and at 22:25, in the 10:00 and 22:15 windows.
///
/// At 22:29, the 10:00 session and the 10:00 window have expired; the others have not.
async fn seed_auth_rows(pool: &PgPool) {
    bootstrap(
        pool,
        Arc::new(Argon2Passwords::new()),
        BootstrapInput {
            org_slug: "acme".to_owned(),
            org_name: "Acme".to_owned(),
            country: "US".to_owned(),
            owner_email: "owner@example.com".to_owned(),
            owner_name: "Owner".to_owned(),
            password: Secret::new(PASSWORD.to_owned()),
        },
        at("09:00:00"),
    )
    .await
    .expect("bootstrap");
    assert!(sign_in(pool, "owner@example.com", PASSWORD, "10:00:00").await);
    assert!(!sign_in(pool, "nobody@example.com", PASSWORD, "10:00:00").await);
    assert!(sign_in(pool, "owner@example.com", PASSWORD, "22:20:00").await);
    assert!(!sign_in(pool, "nobody@example.com", PASSWORD, "22:25:00").await);
    assert_eq!(sessions(pool).await, 2);
    assert_eq!(
        throttle_windows(pool).await,
        vec![at("10:00:00").as_second(), at("22:15:00").as_second()]
    );
}

async fn sessions(pool: &PgPool) -> usize {
    testing::snapshot(pool, "sessions").await.len()
}

/// The distinct start of every login throttling window, in seconds, ascending.
async fn throttle_windows(pool: &PgPool) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT DISTINCT extract(epoch FROM window_start)::bigint
         FROM login_throttle_windows ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn rate_windows(pool: &PgPool) -> usize {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM llm_rate_windows")
        .fetch_one(pool)
        .await
        .unwrap();
    usize::try_from(count).unwrap()
}

/// Adds an LLM rate window at 09:00, which has expired at 22:29.
async fn seed_expired_rate_window(pool: &PgPool) {
    let org = ats_core::testing::any_organization(pool).await.as_uuid();
    assert!(
        PgUsageStore::new(pool.clone())
            .take_rate_slot(org, at("09:00:00"), 5)
            .await
            .unwrap()
    );
}

async fn rename(pool: &PgPool, from: &str, to: &str) {
    sqlx::raw_sql(&format!("ALTER TABLE {from} RENAME TO {to}"))
        .execute(pool)
        .await
        .expect("rename the table");
}

/// ADR 0003 §3: one run of the existing purge job also deletes expired sessions and ended
/// throttling windows, and keeps the live ones. The clock is injected: nothing waits on time.
#[tokio::test]
async fn the_purge_job_also_deletes_expired_sessions_and_throttle_windows() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    sqlx::raw_sql(DONE_TRIGGER)
        .execute(&pool)
        .await
        .expect("install the completion trigger");
    let mut done = PgListener::connect_with(&pool).await.expect("listener");
    done.listen(DONE_CHANNEL).await.expect("listen");
    seed_auth_rows(&pool).await;
    seed_expired_rate_window(&pool).await;

    let workers = Workers::start_with_clock(
        pool.clone(),
        ats_core::testing::digest_keys(),
        Arc::new(ManualClock::new(at("22:29:00"))),
    )
    .await
    .expect("start workers");
    workers
        .purge_rate_windows()
        .enqueue(&PurgeRateWindows {})
        .await
        .expect("enqueue");
    let done = common::done_of(&mut done, PURGE_RATE_WINDOWS_JOB).await;
    assert_eq!(done, format!("{PURGE_RATE_WINDOWS_JOB}:succeeded"));

    assert_eq!(sessions(&pool).await, 1, "the 22:20 session is kept");
    assert_eq!(
        throttle_windows(&pool).await,
        vec![at("22:15:00").as_second()],
        "the current window is kept"
    );
    assert_eq!(
        rate_windows(&pool).await,
        0,
        "both purges ran in one job run"
    );

    workers
        .shutdown()
        .await
        .expect("workers stop without error");
    pool.close().await;
}

/// A failure in one purge does not stop or hide the other: the other still deletes its rows,
/// and the error names each purge that failed.
#[tokio::test]
async fn a_failed_purge_does_not_hide_or_stop_the_other() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    seed_auth_rows(&pool).await;
    seed_expired_rate_window(&pool).await;
    let clock = ManualClock::new(at("22:29:00"));

    rename(&pool, "llm_rate_windows", "llm_rate_windows_moved").await;
    assert_eq!(
        purge_expired(&pool, &clock).await,
        Err(PurgeExpiredFailed::RateWindows)
    );
    assert_eq!(sessions(&pool).await, 1, "expired sessions are deleted");
    assert_eq!(
        throttle_windows(&pool).await,
        vec![at("22:15:00").as_second()],
        "ended throttling windows are deleted"
    );
    rename(&pool, "llm_rate_windows_moved", "llm_rate_windows").await;

    rename(
        &pool,
        "login_throttle_windows",
        "login_throttle_windows_moved",
    )
    .await;
    assert_eq!(
        purge_expired(&pool, &clock).await,
        Err(PurgeExpiredFailed::AuthExpiry)
    );
    assert_eq!(
        rate_windows(&pool).await,
        0,
        "expired rate windows are deleted"
    );

    rename(&pool, "llm_rate_windows", "llm_rate_windows_moved").await;
    assert_eq!(
        purge_expired(&pool, &clock).await,
        Err(PurgeExpiredFailed::Both)
    );
    rename(&pool, "llm_rate_windows_moved", "llm_rate_windows").await;
    rename(
        &pool,
        "login_throttle_windows_moved",
        "login_throttle_windows",
    )
    .await;
    assert_eq!(purge_expired(&pool, &clock).await, Ok(()));
    pool.close().await;
}

/// Underway logs a step error with its `Display`, so the text is fixed and names each purge
/// that failed: one failure never hides the other in the log.
#[test]
fn the_step_error_is_fixed_text() {
    assert_eq!(
        PurgeExpiredFailed::RateWindows.to_string(),
        "purging expired LLM rate windows failed"
    );
    assert_eq!(
        PurgeExpiredFailed::AuthExpiry.to_string(),
        "purging expired sessions and login throttling windows failed"
    );
    assert_eq!(
        PurgeExpiredFailed::Both.to_string(),
        "purging expired LLM rate windows failed; \
         purging expired sessions and login throttling windows failed"
    );
}

/// The answer to a person says that an unconfirmed application is deleted within 72 hours. It can
/// be confirmed for 48, so the purge must run at least once in each following 24 hours.
#[test]
fn the_purge_runs_more_than_once_a_day() {
    let schedule: underway::ZonedSchedule = PURGE_RATE_WINDOWS_SCHEDULE.parse().unwrap();
    // More runs than one day holds at this interval.
    let runs: Vec<Timestamp> = schedule
        .iter()
        .take(200)
        .map(|run| run.timestamp())
        .collect();
    for pair in runs.windows(2) {
        assert!(pair[1].duration_since(pair[0]).as_hours() < 24);
    }
}

/// A failed application purge is named in the step error, alone and beside another failure.
#[tokio::test]
async fn a_failed_application_purge_is_named() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let clock = ManualClock::new(at("22:29:00"));

    rename(&pool, "confirmation_email_days", "email_days_moved").await;
    let error = purge_expired(&pool, &clock).await.unwrap_err();
    assert_eq!(error, PurgeExpiredFailed::Applications);
    assert_eq!(
        error.to_string(),
        "purging expired applications and confirmation records failed"
    );

    rename(&pool, "sso_sign_in_flows", "sso_flows_moved").await;
    assert_eq!(
        purge_expired(&pool, &clock).await,
        Err(PurgeExpiredFailed::PurgeAndApplications(Box::new(
            PurgeExpiredFailed::AuthExpiry
        )))
    );
    pool.close().await;
}

#[tokio::test]
async fn periodic_maintenance_interrupts_abandoned_architect_calls() {
    use ats_core::{
        ai::AiCallContext,
        ids::{JobId, UserId},
        privacy::audit::Actor,
    };
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let org = testing::any_organization(&pool).await;
    let unit = testing::create_business_unit(&pool, org, "Architect").await;
    let ctx = AiCallContext {
        organization_id: org.as_uuid(),
        purpose: ats_core::jobs::architect::PURPOSE,
        request_id: "restart".into(),
    };
    let id = PgUsageStore::new(pool.clone())
        .reserve_architect(
            &ctx,
            unit,
            JobId::new(),
            Actor::User(UserId::new()),
            &Default::default(),
        )
        .await
        .unwrap();
    sqlx::query("UPDATE llm_usage_records SET pending_until = now() - interval '1 day' WHERE organization_id = $1 AND id = $2")
        .bind(org.as_uuid()).bind(id).execute(&pool).await.unwrap();
    purge_expired(&pool, &ManualClock::new(Timestamp::now()))
        .await
        .unwrap();
    let outcome: String = sqlx::query_scalar(
        "SELECT outcome FROM llm_usage_records WHERE organization_id=$1 AND id=$2",
    )
    .bind(org.as_uuid())
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(outcome, "interrupted");
    pool.close().await;
}
