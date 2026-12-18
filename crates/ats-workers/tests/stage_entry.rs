//! Runs the production stage-entry queue adapter through an Underway worker.

use std::{sync::Arc, time::Duration};

use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::email::RecordingEmailSender;
use ats_core::ids::{ApplicationId, JobId, PipelineStageId};
use ats_core::pipeline::{applications, automations::STAGE_ENTRY_JOB, stages};
use ats_core::repo::{self, candidates::CreatedBy};
use ats_core::testing::{self, TestDatabase};
use ats_workers::{WorkerSettings, Workers, stage_entry::StageEntrySettings};
use sqlx::postgres::PgListener;
use uuid::Uuid;

#[tokio::test]
async fn a_committed_stage_entry_job_retries_and_completes() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (organization, unit) = testing::create_organization(&pool, "stage-entry-worker").await;
    let owner = testing::insert_user(
        &pool,
        organization,
        "owner@example.test",
        OrgRole::Owner,
        None,
    )
    .await;
    let now = "2026-01-01T00:00:00Z".parse().unwrap();
    let candidate = testing::insert_candidate(
        &pool,
        organization,
        unit,
        owner,
        "Example Candidate",
        "candidate@example.test",
        now,
    )
    .await;
    let fixture =
        testing::pipeline::insert_application(&pool, organization, unit, candidate, owner, now)
            .await;
    let job = JobId::from_uuid(fixture.job_id);
    let target = PipelineStageId::from_uuid(fixture.interview_stage_id);
    let mut tx = testing::tenant_tx(&pool, organization).await;
    stages::update(
        &mut tx,
        unit,
        job,
        target,
        stages::StagePatch {
            name: None,
            after_stage_id: None,
            entry_automations: Some(vec![stages::Automation::SendCandidateEmail {
                id: Uuid::new_v4(),
                subject: "Hello {{candidate_name}}".into(),
                body: "Interview details".into(),
            }]),
        },
        now,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    sqlx::raw_sql(
        "
        CREATE FUNCTION public.test_stage_entry_done() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
          PERFORM pg_notify('stage_entry_done', NEW.state::text);
          RETURN NEW;
        END $$;
        CREATE TRIGGER test_stage_entry_done AFTER UPDATE OF state ON underway.task
          FOR EACH ROW WHEN (NEW.task_queue_name = 'pipeline.stage_entry'
            AND NEW.state IN ('pending', 'succeeded', 'failed', 'cancelled'))
          EXECUTE FUNCTION public.test_stage_entry_done();
    ",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut listener = PgListener::connect_with(&pool).await.unwrap();
    listener.listen("stage_entry_done").await.unwrap();
    let sender = Arc::new(RecordingEmailSender::new());
    sender.fail_next(ats_core::email::EmailError::Unavailable);
    let clock = Arc::new(ManualClock::new(now));
    let workers = Workers::start_with(
        pool.clone(),
        WorkerSettings {
            clock: clock.clone(),
            stage_entry: Some(StageEntrySettings {
                sender: Some(sender.clone()),
                clock,
                public_origin: Some("https://ats.example.test".into()),
                lock_timeout: Duration::from_secs(2),
                send_deadline: Duration::from_secs(30),
            }),
            ..WorkerSettings::new(testing::digest_keys())
        },
    )
    .await
    .unwrap();
    let queue = workers.stage_entry().unwrap();
    let mut tx = testing::tenant_tx(&pool, organization).await;
    applications::move_stage(
        &mut tx,
        unit,
        applications::Move {
            job: None,
            to_stage: target,
            items: vec![applications::MoveItem {
                application: ApplicationId::from_uuid(fixture.application_id),
                from_stage: PipelineStageId::from_uuid(fixture.applied_stage_id),
            }],
            moved_by: CreatedBy::User(owner),
            trace_id: None,
            at: now,
        },
        queue,
    )
    .await
    .unwrap();
    assert!(sender.sent().is_empty());
    tx.commit().await.unwrap();
    let notification = tokio::time::timeout(Duration::from_secs(20), listener.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(notification.payload(), "pending");
    let (attempts, initial, maximum, coefficient, delay, timeout): (i32, i32, i32, f64, f64, f64) =
        sqlx::query_as(
            "SELECT (retry_policy).max_attempts, (retry_policy).initial_interval_ms,
            (retry_policy).max_interval_ms, (retry_policy).backoff_coefficient,
            extract(epoch FROM delay)::float8, extract(epoch FROM timeout)::float8
            FROM underway.task WHERE task_queue_name = $1",
        )
        .bind(STAGE_ENTRY_JOB)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        (attempts, initial, maximum, coefficient, delay),
        (6, 30_000, 900_000, 2.0, 30.0)
    );
    assert!(
        timeout > 100.0 * 30.0,
        "the job must allow all 100 provider deadlines"
    );
    sqlx::query("UPDATE underway.task SET delay = interval '0' WHERE task_queue_name = $1")
        .bind(STAGE_ENTRY_JOB)
        .execute(&pool)
        .await
        .unwrap();
    let notification = tokio::time::timeout(Duration::from_secs(20), listener.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(notification.payload(), "succeeded");
    let sent = sender.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].email.subject(), "Hello Example Candidate");
    let mut tx = testing::tenant_tx(&pool, organization).await;
    let runs = repo::stage_automation_runs::summaries(&mut tx, unit, fixture.application_id)
        .await
        .unwrap();
    assert_eq!(runs[0].status, "sent");
    assert_eq!(
        sent[0].email.idempotency_key().as_str(),
        runs[0].id.to_string()
    );
    tx.commit().await.unwrap();
    let completed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task WHERE task_queue_name = $1 AND state = 'succeeded'",
    )
    .bind(STAGE_ENTRY_JOB)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(completed, 1);
    workers.shutdown().await.unwrap();
}
