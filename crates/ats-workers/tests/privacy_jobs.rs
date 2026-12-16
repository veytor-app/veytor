//! The privacy jobs on a real PostgreSQL 17 queue (consent and privacy spec §7.6, §7.8): the
//! daily `privacy.retention_sweep` enqueues one `privacy.sweep_organization` per organization
//! with due work, with the organization's ID only, each of those erases in its own tenant scope,
//! and `Workers::start_with` records the sweep's schedule.

use std::sync::Arc;

use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::privacy::erasure::Erasure;
use ats_core::privacy::jobs::{self, RETENTION_SWEEP_JOB, RetentionSweep, SWEEP_ORGANIZATION_JOB};
use ats_core::testing::{self, TestDatabase};
use ats_workers::{WorkerSettings, Workers, retention_sweep_schedule};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;

async fn sweep_inputs(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT (input -> 'step_input')::text FROM underway.task
         WHERE task_queue_name = $1 ORDER BY input -> 'step_input' ->> 'organization_id'",
    )
    .bind(SWEEP_ORGANIZATION_JOB)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_daily_sweep_enqueues_one_job_per_organization_with_due_work() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let created: Timestamp = "2026-01-05T10:00:00Z".parse().unwrap();
    let now = created + SignedDuration::from_hours(400 * 24);
    let mut due = Vec::new();
    let mut candidates = Vec::new();
    for slug in ["sweep-a", "sweep-b"] {
        let (org, unit) = testing::create_organization(&pool, slug).await;
        let owner = testing::insert_user(
            &pool,
            org,
            &format!("owner@{slug}.example"),
            OrgRole::Owner,
            None,
        )
        .await;
        // Kept for a year after its last activity: due at `now`.
        let id = testing::insert_candidate(
            &pool,
            org,
            unit,
            owner,
            "Due Candidate",
            &format!("due@{slug}.example"),
            created,
        )
        .await;
        due.push(org);
        candidates.push((org, unit, id));
    }
    let (idle, idle_unit) = testing::create_organization(&pool, "sweep-idle").await;
    let owner = testing::insert_user(&pool, idle, "owner@idle.example", OrgRole::Owner, None).await;
    testing::insert_candidate(
        &pool,
        idle,
        idle_unit,
        owner,
        "Recent",
        "recent@idle.example",
        now,
    )
    .await;

    let clock = Arc::new(ManualClock::new(now));
    let sweep = jobs::sweep_organization_job(
        Erasure::new(pool.clone(), testing::digest_keys()),
        clock.clone(),
        None,
    )
    .await
    .unwrap();
    let daily = jobs::retention_sweep_job(pool.clone(), sweep.clone(), clock)
        .await
        .unwrap();
    daily.enqueue(&RetentionSweep {}).await.unwrap();
    assert!(daily.worker().process_next_task().await.unwrap().is_some());

    due.sort();
    let expected: Vec<String> = due
        .iter()
        .map(|org| format!("{{\"organization_id\": \"{org}\"}}"))
        .collect();
    assert_eq!(
        sweep_inputs(&pool).await,
        expected,
        "IDs only, one per due organization"
    );

    for _ in &due {
        assert!(sweep.worker().process_next_task().await.unwrap().is_some());
    }
    for (org, unit, id) in candidates {
        let mut tx = testing::tenant_tx(&pool, org).await;
        let candidate = ats_core::repo::candidates::get(&mut tx, unit, id)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(candidate.anonymized_at, Some(now));
        assert!(candidate.full_name.is_none() && candidate.email.is_none());
    }
    let states: Vec<String> =
        sqlx::query_scalar("SELECT state::text FROM underway.task WHERE task_queue_name = $1")
            .bind(SWEEP_ORGANIZATION_JOB)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(states, ["succeeded", "succeeded"]);
}

#[tokio::test]
async fn the_workers_record_the_retention_sweep_schedule() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let workers = Workers::start_with(
        pool.clone(),
        WorkerSettings {
            retention_sweep: retention_sweep_schedule("30 4 * * 1").unwrap(),
            ..WorkerSettings::new(testing::digest_keys())
        },
    )
    .await
    .unwrap();
    let recorded: (String, String) = sqlx::query_as(
        "SELECT schedule, timezone FROM underway.task_schedule WHERE task_queue_name = $1",
    )
    .bind(RETENTION_SWEEP_JOB)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(recorded, ("0 30 4 * * 1".to_owned(), "UTC".to_owned()));
    workers.shutdown().await.unwrap();
}

#[test]
fn the_retention_sweep_schedule_is_a_five_field_utc_cron_expression() {
    assert!(retention_sweep_schedule(jobs::DEFAULT_RETENTION_SWEEP_SCHEDULE).is_ok());
    assert!(retention_sweep_schedule(" 15  2 * * * ").is_ok());
    for invalid in [
        "",
        "0 3 * *",
        "0 0 3 * * *",
        "61 3 * * *",
        "0 3 * * * [UTC]",
        "daily",
    ] {
        assert!(retention_sweep_schedule(invalid).is_err(), "{invalid}");
    }
}
