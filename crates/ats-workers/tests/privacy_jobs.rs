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
        None,
    )
    .await
    .unwrap();
    let recovery = jobs::recover_key_notices_job(pool.clone(), clock.clone())
        .await
        .unwrap();
    let daily = jobs::retention_sweep_job(pool.clone(), sweep.clone(), recovery.clone(), clock)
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
async fn a_failed_key_notice_audit_does_not_stop_privacy_notice_delivery() {
    use ats_core::email::RecordingEmailSender;
    use ats_core::privacy::audit::{Actor, ContactKey};
    use ats_core::privacy::key_notices;
    use ats_core::privacy::notice::{self, AuditContext, Dispatcher};

    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let now: Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
    let clock = Arc::new(ManualClock::new(now));
    let (org, unit) = testing::create_organization(&pool, "audit-recovery").await;
    let owner = testing::insert_user(&pool, org, "owner@example.test", OrgRole::Owner, None).await;
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        owner,
        "Due Notice",
        "candidate@example.test",
        now,
    )
    .await;
    let keys = testing::digest_keys();
    let origin = "https://ats.veytor.test";
    let audit = AuditContext {
        actor: Actor::User(owner),
        trace_id: None,
    };
    let mut tx = testing::tenant_tx(&pool, org).await;
    notice::on_created(
        &mut tx,
        &keys,
        unit,
        candidate,
        Some("candidate@example.test"),
        false,
        Some(origin),
        &audit,
        now,
    )
    .await
    .unwrap()
    .unwrap();
    // One more outcome than the worker's batch limit to exercise its continuation.
    for _ in 0..101 {
        key_notices::prepare(
            &mut tx,
            unit,
            candidate,
            ContactKey::Email,
            &audit,
            now - SignedDuration::from_hours(1),
        )
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();

    sqlx::raw_sql(
        "CREATE FUNCTION refuse_key_audit() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'test audit failure'; END $$;
         CREATE TRIGGER refuse_key_audit BEFORE INSERT ON audit_logs FOR EACH ROW
           WHEN (NEW.action = 'key_notice.undelivered') EXECUTE FUNCTION refuse_key_audit();",
    )
    .execute(&pool)
    .await
    .unwrap();

    let sender = Arc::new(RecordingEmailSender::new());
    let sweep = jobs::sweep_organization_job(
        Erasure::new(pool.clone(), keys.clone()),
        clock.clone(),
        Some(Dispatcher {
            pool: pool.clone(),
            keys,
            sender: sender.clone(),
            clock: clock.clone(),
            public_origin: origin.to_owned(),
            trusted_origins: Vec::new(),
            recovery_origin: None,
        }),
        None,
    )
    .await
    .unwrap();
    let recovery = jobs::recover_key_notices_job(pool.clone(), clock.clone())
        .await
        .unwrap();
    let daily = jobs::retention_sweep_job(pool.clone(), sweep.clone(), recovery.clone(), clock)
        .await
        .unwrap();
    daily.enqueue(&RetentionSweep {}).await.unwrap();
    assert!(daily.worker().process_next_task().await.unwrap().is_some());
    let recovery_worker = recovery.worker();
    let recovery_task = recovery_worker.process_next_task().await.unwrap().unwrap();
    assert_eq!(
        testing::snapshot(&pool, "key_notice_outcomes").await.len(),
        101
    );
    let failed_attempts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task_attempt
         WHERE task_queue_name = $1 AND task_id = $2 AND state = 'failed'",
    )
    .bind(jobs::RECOVER_KEY_NOTICES_JOB)
    .bind(*recovery_task)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(failed_attempts, 1);

    assert!(sweep.worker().process_next_task().await.unwrap().is_some());
    assert_eq!(
        sender.sent().len(),
        1,
        "privacy notice must reach the provider"
    );
    assert_eq!(
        sender.sent()[0].email.to()[0].address(),
        "candidate@example.test"
    );

    sqlx::query("DROP TRIGGER refuse_key_audit ON audit_logs")
        .execute(&pool)
        .await
        .unwrap();
    // Make the queue's scheduled retry eligible without waiting for wall-clock time.
    sqlx::query(
        "UPDATE underway.task SET delay = interval '0' WHERE task_queue_name = $1 AND id = $2",
    )
    .bind(jobs::RECOVER_KEY_NOTICES_JOB)
    .bind(*recovery_task)
    .execute(&pool)
    .await
    .unwrap();
    let retried = recovery_worker.process_next_task().await.unwrap().unwrap();
    assert_eq!(retried, recovery_task);
    assert_eq!(
        testing::snapshot(&pool, "key_notice_outcomes").await.len(),
        1
    );
    assert!(recovery_worker.process_next_task().await.unwrap().is_some());
    assert!(recovery_worker.process_next_task().await.unwrap().is_none());
    assert!(
        testing::snapshot(&pool, "key_notice_outcomes")
            .await
            .is_empty()
    );
    let audit = testing::snapshot(&pool, "audit_logs").await;
    assert_eq!(
        audit
            .iter()
            .filter(|row| row.contains("key_notice.undelivered"))
            .count(),
        101
    );
    assert_eq!(
        sender.sent().len(),
        1,
        "audit recovery must make no provider calls"
    );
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
    let live: (String, String) = sqlx::query_as(
        "SELECT schedule, timezone FROM underway.task_schedule WHERE task_queue_name = $1",
    )
    .bind(ats_workers::PIPELINE_EVENTS_SWEEP_JOB)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(live, ("0 * * * * *".to_owned(), "UTC".to_owned()));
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

#[tokio::test]
async fn live_board_scheduled_job_samples_the_quiet_horizon() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let job = ats_workers::sweep_pipeline_events_job(pool.clone())
        .await
        .unwrap();
    job.enqueue(&ats_workers::SweepPipelineEvents {})
        .await
        .unwrap();
    assert!(job.worker().process_next_task().await.unwrap().is_some());
    let samples: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pipeline_event_horizons WHERE horizon > 0")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(samples, 1);
}

#[tokio::test]
async fn delayed_sweep_and_retry_keep_the_daily_dispatch_cutoff() {
    use ats_core::privacy::requests::RequestStatus;
    use ats_core::repo::privacy_requests;

    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let start: Timestamp = "2026-12-01T03:00:00Z".parse().unwrap();
    let due = start + SignedDuration::from_hours(7);
    let clock = Arc::new(ManualClock::new(start));
    let (org, unit) = testing::create_organization(&pool, "delayed").await;
    let owner = testing::insert_user(&pool, org, "owner@example.test", OrgRole::Owner, None).await;
    let early = testing::insert_candidate(
        &pool,
        org,
        unit,
        owner,
        "Early",
        "early@example.test",
        start - SignedDuration::from_hours(400 * 24),
    )
    .await;
    let later = testing::insert_candidate(
        &pool,
        org,
        unit,
        owner,
        "Later",
        "later@example.test",
        due - SignedDuration::from_hours(365 * 24),
    )
    .await;
    let request = uuid::Uuid::new_v4();
    let mut tx = testing::tenant_tx(&pool, org).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO privacy_requests (id, organization_id, business_unit_id, candidate_id,
         kind, status, requested_by, due_at, execute_after, created_at)
         VALUES ('{request}', '{org}', '{unit}', '{later}', 'erasure', 'scheduled',
         'candidate', '{due}', '{due}', '{start}')"
        ),
    )
    .await;
    tx.commit().await.unwrap();

    let sweep = jobs::sweep_organization_job(
        Erasure::new(pool.clone(), testing::digest_keys()),
        clock.clone(),
        None,
        None,
    )
    .await
    .unwrap();
    let recovery = jobs::recover_key_notices_job(pool.clone(), clock.clone())
        .await
        .unwrap();
    let daily = jobs::retention_sweep_job(pool.clone(), sweep.clone(), recovery, clock.clone())
        .await
        .unwrap();
    daily.enqueue(&RetentionSweep {}).await.unwrap();
    // Fail the daily task after the first organization job commits.
    sqlx::query("ALTER TABLE key_notice_outcomes RENAME TO unavailable_notices")
        .execute(&pool)
        .await
        .unwrap();
    let parent = daily.worker().process_next_task().await.unwrap().unwrap();
    assert_eq!(sweep_inputs(&pool).await.len(), 1);
    sqlx::query("ALTER TABLE unavailable_notices RENAME TO key_notice_outcomes")
        .execute(&pool)
        .await
        .unwrap();
    clock.set(start + SignedDuration::from_hours(8));
    sqlx::query(
        "UPDATE underway.task SET delay = interval '0' WHERE task_queue_name = $1 AND id = $2",
    )
    .bind(RETENTION_SWEEP_JOB)
    .bind(*parent)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        daily.worker().process_next_task().await.unwrap().unwrap(),
        parent
    );
    assert_eq!(
        sweep_inputs(&pool).await,
        vec![format!("{{\"organization_id\": \"{org}\"}}"); 2]
    );

    let assert_pending = async |tx: &mut ats_core::tenancy::TenantTx| {
        let pending = privacy_requests::find(tx, unit, request, Some(later))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pending.status, RequestStatus::Scheduled);
        assert_eq!(pending.execute_after, Some(due));
        assert!(pending.completed_at.is_none());
    };

    // Fail stale outbox recovery after the erasure batches have committed.
    sqlx::query("ALTER TABLE object_deletions RENAME TO unavailable_outbox")
        .execute(&pool)
        .await
        .unwrap();
    let worker = sweep.worker();
    let task = worker.process_next_task().await.unwrap().unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert_eq!(
        ats_core::repo::candidates::get(&mut tx, unit, early)
            .await
            .unwrap()
            .unwrap()
            .anonymized_at,
        Some(start + SignedDuration::from_hours(8))
    );
    assert_pending(&mut tx).await;
    tx.commit().await.unwrap();

    sqlx::query("ALTER TABLE unavailable_outbox RENAME TO object_deletions")
        .execute(&pool)
        .await
        .unwrap();
    // Keep the failed child out of contention until its sibling has finished.
    sqlx::query(
        "UPDATE underway.task SET delay = interval '1 day' WHERE task_queue_name = $1 AND id = $2",
    )
    .bind(SWEEP_ORGANIZATION_JOB)
    .bind(*task)
    .execute(&pool)
    .await
    .unwrap();
    let sibling = worker.process_next_task().await.unwrap().unwrap();
    assert_ne!(sibling, task);
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert_pending(&mut tx).await;
    tx.commit().await.unwrap();
    sqlx::query(
        "UPDATE underway.task SET delay = interval '0' WHERE task_queue_name = $1 AND id = $2",
    )
    .bind(SWEEP_ORGANIZATION_JOB)
    .bind(*task)
    .execute(&pool)
    .await
    .unwrap();
    clock.set(start + SignedDuration::from_hours(9));
    assert_eq!(worker.process_next_task().await.unwrap().unwrap(), task);
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert_pending(&mut tx).await;
    tx.commit().await.unwrap();

    clock.set(start + SignedDuration::from_hours(24));
    daily.enqueue(&RetentionSweep {}).await.unwrap();
    // The recurring scheduler reuses its serialized input, including the job ID.
    sqlx::query(
        "UPDATE underway.task AS next SET input = first.input FROM underway.task AS first
         WHERE next.task_queue_name = $1 AND first.task_queue_name = $1
           AND first.id = $2 AND next.id <> first.id",
    )
    .bind(RETENTION_SWEEP_JOB)
    .bind(*parent)
    .execute(&pool)
    .await
    .unwrap();
    daily.worker().process_next_task().await.unwrap().unwrap();
    worker.process_next_task().await.unwrap().unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    let completed = privacy_requests::find(&mut tx, unit, request, Some(later))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completed.status, RequestStatus::Completed);
    tx.commit().await.unwrap();
    assert_eq!(
        testing::snapshot(&pool, "audit_logs")
            .await
            .iter()
            .filter(|row| row.contains("erasure.completed") && row.contains(&later.to_string()))
            .count(),
        1
    );
}
