//! Runs the production stage-entry queue adapter through an Underway worker.

use std::{sync::Arc, time::Duration};

use ats_core::ai::{Clock, ManualClock};
use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::email::{
    BoxFuture, EmailError, EmailSender, OutboundEmail, RecordingEmailSender, SentEmail,
};
use ats_core::ids::{ApplicationId, JobId, PipelineStageId};
use ats_core::pipeline::{
    applications,
    automations::{STAGE_ENTRY_JOB, StageEntryInput, StageEntryQueue},
    stages,
};
use ats_core::repo::{self, candidates::CreatedBy};
use ats_core::testing::{self, TestDatabase};
use ats_workers::{
    WorkerSettings, Workers,
    stage_entry::{StageEntryJob, StageEntrySettings},
};
use sqlx::postgres::PgListener;
use uuid::Uuid;

struct ControlledSender {
    recording: RecordingEmailSender,
    clock: Arc<ManualClock>,
}

impl EmailSender for ControlledSender {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            self.clock.advance(Duration::from_secs(29));
            self.recording.send(email).await
        })
    }
}

#[tokio::test]
async fn a_committed_stage_entry_job_retries_and_completes() {
    deliver_transition(false).await;
}

#[tokio::test]
async fn a_maximum_recipient_transition_has_a_budget_for_every_send() {
    deliver_transition(true).await;
}

async fn deliver_transition(maximum: bool) {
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
    let automations = if maximum {
        let mut users = Vec::new();
        for index in 0..20 {
            users.push(
                testing::insert_user(
                    &pool,
                    organization,
                    &format!("admin-{index}@example.test"),
                    OrgRole::Admin,
                    None,
                )
                .await
                .as_uuid(),
            );
        }
        (0..5)
            .map(|_| stages::Automation::NotifyUsers {
                id: Uuid::new_v4(),
                user_ids: users.clone(),
                message: None,
            })
            .collect()
    } else {
        vec![stages::Automation::SendCandidateEmail {
            id: Uuid::new_v4(),
            subject: "Hello {{candidate_name}}".into(),
            body: "Interview details".into(),
        }]
    };
    let mut tx = testing::tenant_tx(&pool, organization).await;
    stages::update(
        &mut tx,
        unit,
        job,
        target,
        stages::StagePatch {
            name: None,
            after_stage_id: None,
            entry_automations: Some(automations),
            expected_entry_automations: None,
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
    let clock = Arc::new(ManualClock::new(now));
    let sender = Arc::new(ControlledSender {
        recording: RecordingEmailSender::new(),
        clock: clock.clone(),
    });
    if !maximum {
        sender.recording.fail_next(EmailError::Unavailable);
    }
    let workers = Workers::start_with(
        pool.clone(),
        WorkerSettings {
            clock: clock.clone(),
            stage_entry: Some(StageEntrySettings {
                assessments: None,
                keys: ats_core::testing::digest_keys(),
                sender: Some(sender.clone()),
                clock: clock.clone(),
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
                expected_revision: 0,
            }],
            moved_by: CreatedBy::User(owner).into(),
            trace_id: None,
            at: now,
            candidate_message_provenance: None,
        },
        queue,
    )
    .await
    .unwrap();
    assert!(sender.recording.sent().is_empty());
    tx.commit().await.unwrap();
    let notification = tokio::time::timeout(Duration::from_secs(60), listener.recv())
        .await
        .unwrap()
        .unwrap();
    if maximum {
        assert_eq!(notification.payload(), "succeeded");
        assert_eq!(
            clock.now(),
            now.checked_add(Duration::from_secs(100 * 29)).unwrap()
        );
    } else {
        assert_eq!(notification.payload(), "pending");
        let (attempts, initial, maximum_interval, coefficient): (i32, i32, i32, f64) =
            sqlx::query_as(
                "SELECT (retry_policy).max_attempts, (retry_policy).initial_interval_ms,
                (retry_policy).max_interval_ms, (retry_policy).backoff_coefficient
                FROM underway.task WHERE task_queue_name = $1",
            )
            .bind(STAGE_ENTRY_JOB)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            (attempts, initial, maximum_interval, coefficient),
            (6, 30_000, 900_000, 2.0)
        );
        // Due one backoff after the failure, which fell between the attempt's start and now.
        let due_one_backoff_after_the_failure: bool = sqlx::query_scalar(
            "SELECT t.created_at + t.delay - interval '30 seconds'
                 BETWEEN a.started_at AND clock_timestamp()
             FROM underway.task t
             JOIN underway.task_attempt a
               ON a.task_queue_name = t.task_queue_name AND a.task_id = t.id
             WHERE t.task_queue_name = $1",
        )
        .bind(STAGE_ENTRY_JOB)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(due_one_backoff_after_the_failure);
        sqlx::query("UPDATE underway.task SET delay = interval '0' WHERE task_queue_name = $1")
            .bind(STAGE_ENTRY_JOB)
            .execute(&pool)
            .await
            .unwrap();
        let notification = tokio::time::timeout(Duration::from_secs(60), listener.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(notification.payload(), "succeeded");
    }
    let budget: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM timeout)::float8
        FROM underway.task WHERE task_queue_name = $1",
    )
    .bind(STAGE_ENTRY_JOB)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        budget > 100.0 * 30.0,
        "the job must allow all 100 provider deadlines"
    );
    let sent = sender.recording.sent();
    assert_eq!(sent.len(), if maximum { 100 } else { 1 });
    if !maximum {
        assert_eq!(sent[0].email.subject(), "Hello Example Candidate");
    }
    let mut tx = testing::tenant_tx(&pool, organization).await;
    let runs = repo::stage_automation_runs::summaries(&mut tx, unit, fixture.application_id)
        .await
        .unwrap();
    assert_eq!(runs.len(), sent.len());
    assert!(runs.iter().all(|run| run.status == "sent"));
    let sent_keys: std::collections::BTreeSet<_> = sent
        .iter()
        .map(|message| message.email.idempotency_key().as_str().to_owned())
        .collect();
    let run_keys: std::collections::BTreeSet<_> =
        runs.iter().map(|run| run.id.to_string()).collect();
    assert_eq!(sent_keys, run_keys);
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

#[tokio::test]
async fn a_batch_enqueue_creates_one_job_per_transition_with_the_execution_budget() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let job = StageEntryJob::build(
        pool.clone(),
        StageEntrySettings {
            assessments: None,
            keys: ats_core::testing::digest_keys(),
            sender: None,
            clock: Arc::new(ManualClock::new("2026-01-01T00:00:00Z".parse().unwrap())),
            public_origin: None,
            lock_timeout: Duration::from_secs(2),
            send_deadline: Duration::from_secs(30),
        },
    )
    .await
    .unwrap();
    let inputs: Vec<_> = (0..3)
        .map(|_| StageEntryInput {
            organization_id: Uuid::new_v4(),
            transition_id: Uuid::new_v4(),
        })
        .collect();
    let mut tx = pool.begin().await.unwrap();
    job.enqueue_all(&mut tx, &inputs).await.unwrap();
    tx.commit().await.unwrap();

    let tasks: Vec<(Uuid, Uuid, f64)> = sqlx::query_as(
        "SELECT (input -> 'step_input' ->> 'transition_id')::uuid, (input ->> 'job_id')::uuid,
                extract(epoch FROM timeout)::float8
         FROM underway.task WHERE task_queue_name = $1",
    )
    .bind(STAGE_ENTRY_JOB)
    .fetch_all(&pool)
    .await
    .unwrap();
    let transitions: std::collections::BTreeSet<_> = tasks.iter().map(|task| task.0).collect();
    let wanted: std::collections::BTreeSet<_> = inputs.iter().map(|i| i.transition_id).collect();
    assert_eq!(transitions, wanted);
    let job_runs: std::collections::BTreeSet<_> = tasks.iter().map(|task| task.1).collect();
    assert_eq!(job_runs.len(), inputs.len());
    assert!(tasks.iter().all(|task| task.2 > 100.0 * 30.0), "{tasks:?}");
}
