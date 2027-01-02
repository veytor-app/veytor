//! `serve` on an installation with the two database roles of `docs/deployment/database.md`
//! (tenant-schema-only layout): the API role holds the documented grants and nothing more, the
//! workers start as that role and run a queued job, and no queue input holds personal data.

mod common;

use std::collections::BTreeMap;
use std::process::Command;
use std::time::Duration;

use ats_api::app::{ApiConfig, PreparedApi};
use ats_core::auth::bootstrap::{BootstrapInput, bootstrap};
use ats_core::auth::password::Argon2Passwords;
use ats_core::auth::sessions::StaffPrincipal;
use ats_core::extensions::Extensions;
use ats_core::extensions::interviewer::{
    AiInterviewer, Error, RoomOperation, RoomResult, StaffOperation, StaffResult,
};
use ats_core::ids::BusinessUnitId;
use ats_core::imports::commit::CommitJob;
use ats_core::interviews::room::{
    ATTEMPT_DEADLINE_JOB, AttemptDeadline, EXPIRE_SWEEP_JOB as INTERVIEW_SWEEP_JOB,
    OPT_OUT_NOTICE_JOB, OptOutNotice, RoomLink,
};
use ats_core::jobs::indexing::IndexingAction;
use ats_core::privacy::jobs as privacy;
use ats_core::queue::{
    CalendarSyncInput, EVALUATE_FIT_QUEUE, EXPLAIN_FIT_QUEUE, EvaluateFitInput, ExplainFitInput,
    MessageDeliveryInput, OfferEmailInput, PARSE_RESUME_QUEUE, PURGE_AI_DERIVED_QUEUE,
    ParseResumeInput, PurgeAiDerivedInput, RECOVER_RESCORE_QUEUE, RECOVER_RESUMES_QUEUE,
    REEVALUATE_FIT_QUEUE, RESCORE_APPLICATION_QUEUE, RESCORE_JOB_QUEUE, RESCORE_ORGANIZATION_QUEUE,
    RecoverResumesInput, ReevaluateFitInput, RescoreJobInput, RescoreOrganizationInput,
    SchedulingInvitationInput, SchedulingMessage, SchedulingMessageInput, ScreeningTurnInput,
    StageEntryInput,
};
use ats_core::secret::Secret;
use ats_core::storage::BoxFuture;
use ats_core::talent::queue::{
    BACKFILL_QUEUE, BackfillInput, MAINTAIN_QUEUE, MaintainInput, PURGE_QUEUE, PurgeTalentInput,
    REDISCOVERY_QUEUE, REFRESH_QUEUE, RediscoveryInput, RefreshInput,
};
use ats_core::testing::{self, TestDatabase};
use ats_core::webhooks::DispatchInput;
use ats_workers::queue_upkeep::{QUEUE_UPKEEP_JOB, UpkeepQueue, queue_upkeep_job};
use base64::Engine;
use common::roles::{Login, RoleGuard, admin_options, apply_grants, create_logins, documented_sql};
use common::{CapturedLogs, ORIGIN};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, PgPool};
use uuid::Uuid;

/// What the guide grants the API role on each table of the job queue, and no more. The queue's
/// migration ledger gets nothing.
const QUEUE_PRIVILEGES: [(&str, &[&str]); 5] = [
    ("_sqlx_migrations", &[]),
    ("task", &["SELECT", "INSERT", "UPDATE", "DELETE"]),
    ("task_attempt", &["SELECT", "INSERT", "UPDATE"]),
    ("task_queue", &["INSERT"]),
    ("task_schedule", &["SELECT", "INSERT", "UPDATE"]),
];

/// One input of every queue, by queue name. The test configures every optional job and fails
/// unless `serve` registers exactly these queues, so a new queue states here what its tasks hold.
/// The literals name every field, so a new field does not compile until it is listed.
fn queue_inputs() -> BTreeMap<&'static str, Value> {
    let id = Uuid::new_v4();
    let org = Uuid::new_v4();
    let empty = || json!({});
    let value = |input: serde_json::Result<Value>| input.expect("serialize a queue input");
    let mut inputs = BTreeMap::from([
        (
            ats_core::spam::detect::DETECT_QUEUE,
            value(serde_json::to_value(ats_core::spam::detect::DetectInput {
                organization_id: org,
                business_unit_id: id,
                application_id: id,
            })),
        ),
        (
            ats_core::imports::commit::COMMIT_QUEUE,
            value(serde_json::to_value(CommitJob {
                organization_id: org,
                batch_id: id,
                revision: 1,
            })),
        ),
        (
            ats_core::jobs::indexing::GOOGLE_INDEXING_QUEUE,
            value(serde_json::to_value(
                ats_core::jobs::indexing::GoogleIndexingNotify {
                    organization_id: org,
                    job_id: id,
                    url: format!("{ORIGIN}/careers/acme/jobs/{id}"),
                    action: IndexingAction::Updated,
                },
            )),
        ),
        (
            ats_core::webhooks::DISPATCH_QUEUE,
            value(serde_json::to_value(DispatchInput {
                organization_id: org,
                delivery_id: id,
            })),
        ),
        (
            ats_core::queue::STAGE_ENTRY_QUEUE,
            value(serde_json::to_value(StageEntryInput {
                organization_id: org,
                transition_id: id,
            })),
        ),
        (
            ats_workers::screening::DELIVER_JOB,
            value(serde_json::to_value(MessageDeliveryInput {
                organization_id: org,
                message_id: id,
            })),
        ),
        (
            ats_workers::screening::TURN_JOB,
            value(serde_json::to_value(ScreeningTurnInput {
                organization_id: org,
                session_id: id,
                turn: 1,
                trigger_message_id: id,
            })),
        ),
        (
            ats_workers::offers::EMAIL_JOB,
            value(serde_json::to_value(OfferEmailInput {
                organization_id: org,
                email_id: id,
            })),
        ),
        (
            ats_workers::scheduling::INVITATION_JOB,
            value(serde_json::to_value(SchedulingInvitationInput {
                organization_id: org,
                link_id: id,
            })),
        ),
        (
            ats_core::scheduling::booking::jobs::CALENDAR_SYNC_JOB,
            value(serde_json::to_value(CalendarSyncInput {
                organization_id: org,
                event_id: id,
            })),
        ),
        (
            ats_core::scheduling::booking::jobs::CONFIRMATION_JOB,
            value(serde_json::to_value(SchedulingMessageInput {
                organization_id: org,
                event_id: id,
                message: SchedulingMessage::Confirmation,
            })),
        ),
        (
            ats_core::scheduling::booking::jobs::REMINDER_JOB,
            value(serde_json::to_value(
                ats_core::queue::SchedulingReminderInput {
                    organization_id: org,
                    reminder_id: id,
                },
            )),
        ),
        (
            PARSE_RESUME_QUEUE,
            value(serde_json::to_value(ParseResumeInput {
                organization_id: org,
                business_unit_id: id,
                candidate_id: id,
                parse_id: id,
            })),
        ),
        (
            PURGE_AI_DERIVED_QUEUE,
            value(serde_json::to_value(PurgeAiDerivedInput {
                organization_id: org,
                business_unit_id: id,
                candidate_id: id,
            })),
        ),
        (
            EXPLAIN_FIT_QUEUE,
            value(serde_json::to_value(ExplainFitInput {
                organization_id: org,
                business_unit_id: id,
                application_id: id,
            })),
        ),
        (
            EVALUATE_FIT_QUEUE,
            value(serde_json::to_value(EvaluateFitInput {
                organization_id: org,
                business_unit_id: id,
                application_id: id,
                in_bulk: false,
            })),
        ),
        (
            REEVALUATE_FIT_QUEUE,
            value(serde_json::to_value(ReevaluateFitInput {
                organization_id: org,
                business_unit_id: id,
                job_id: id,
            })),
        ),
        (
            RESCORE_JOB_QUEUE,
            value(serde_json::to_value(RescoreJobInput {
                organization_id: org,
                business_unit_id: id,
                job_id: id,
                calibration_version: 1,
                match_settings_version: 1,
            })),
        ),
        (
            RECOVER_RESCORE_QUEUE,
            value(serde_json::to_value(RescoreJobInput {
                organization_id: org,
                business_unit_id: id,
                job_id: id,
                calibration_version: 1,
                match_settings_version: 1,
            })),
        ),
        (
            RESCORE_APPLICATION_QUEUE,
            value(serde_json::to_value(EvaluateFitInput {
                organization_id: org,
                business_unit_id: id,
                application_id: id,
                in_bulk: false,
            })),
        ),
        // The target, when a stored change sets one, is a digest of the configuration.
        (
            RESCORE_ORGANIZATION_QUEUE,
            value(serde_json::to_value(RescoreOrganizationInput {
                organization_id: org,
                target: None,
            })),
        ),
        (
            RECOVER_RESUMES_QUEUE,
            value(serde_json::to_value(RecoverResumesInput {
                organization_id: Some(org),
                after_candidate_id: Some(id),
            })),
        ),
        (
            ats_core::interviews::privacy::PURGE_CONSENT_JOB,
            value(serde_json::to_value(
                ats_core::interviews::privacy::PurgeConsent {
                    organization_id: org,
                    business_unit_id: id,
                    candidate_id: id,
                    withdrawal_id: id,
                },
            )),
        ),
        (
            ATTEMPT_DEADLINE_JOB,
            value(serde_json::to_value(AttemptDeadline {
                organization_id: org,
                business_unit_id: id,
                interview_id: id,
                attempt_id: id,
            })),
        ),
        (
            OPT_OUT_NOTICE_JOB,
            value(serde_json::to_value(OptOutNotice {
                organization_id: org,
                business_unit_id: id,
                interview_id: id,
            })),
        ),
        (
            privacy::DELIVER_NOTICE_JOB,
            value(serde_json::to_value(privacy::DeliverNotice {
                organization_id: org,
                business_unit_id: id,
                candidate_id: id,
                attempt_id: id,
            })),
        ),
        (
            privacy::DELETE_OBJECTS_JOB,
            value(serde_json::to_value(privacy::DeleteObjects {
                organization_id: org,
                erasure_request_id: id,
            })),
        ),
        (
            privacy::SWEEP_ORGANIZATION_JOB,
            value(serde_json::to_value(privacy::SweepOrganization {
                organization_id: org,
            })),
        ),
        (
            privacy::RECOVER_KEY_NOTICES_JOB,
            value(serde_json::to_value(privacy::RecoverKeyNotices {
                organization_id: org,
            })),
        ),
        (
            privacy::DELETE_DUE_OBJECTS_JOB,
            value(serde_json::to_value(privacy::DeleteDueObjects {
                organization_id: org,
            })),
        ),
        (
            ats_core::imports::jobs::INSPECT_QUEUE,
            value(serde_json::to_value(ats_core::imports::jobs::ImportJob {
                organization_id: org,
                batch_id: id,
                revision: 1,
            })),
        ),
        (
            ats_core::imports::jobs::DRY_RUN_QUEUE,
            value(serde_json::to_value(ats_core::imports::jobs::ImportJob {
                organization_id: org,
                batch_id: id,
                revision: 1,
            })),
        ),
        (
            REFRESH_QUEUE,
            value(serde_json::to_value(RefreshInput {
                organization_id: org,
                business_unit_id: id,
                candidate_id: id,
                attempt: 0,
                refused: 0,
            })),
        ),
        (
            PURGE_QUEUE,
            value(serde_json::to_value(PurgeTalentInput {
                organization_id: org,
                business_unit_id: id,
                candidate_id: id,
            })),
        ),
        (
            REDISCOVERY_QUEUE,
            value(serde_json::to_value(RediscoveryInput {
                organization_id: org,
                run_id: id,
            })),
        ),
        (
            BACKFILL_QUEUE,
            value(serde_json::to_value(BackfillInput {
                organization_id: org,
                index_version: 1,
                after: Some(id),
            })),
        ),
        (
            MAINTAIN_QUEUE,
            value(serde_json::to_value(MaintainInput {
                organization_id: org,
            })),
        ),
    ]);
    // Scheduled ticks: their inputs have no fields.
    for queue in [
        ats_workers::NOOP_JOB,
        QUEUE_UPKEEP_JOB,
        ats_workers::PURGE_RATE_WINDOWS_JOB,
        ats_workers::PIPELINE_EVENTS_SWEEP_JOB,
        ats_workers::PIPELINE_COUNTS_FOLD_JOB,
        ats_workers::RECORD_ADDRESSES_JOB,
        privacy::RETENTION_SWEEP_JOB,
        privacy::ENQUEUE_DUE_DELETIONS_JOB,
        ats_workers::screening::EXPIRE_SWEEP_JOB,
        INTERVIEW_SWEEP_JOB,
        ats_workers::fast_apply_jobs::CONFIRMATION_EMAIL_JOB,
        ats_workers::fast_apply_jobs::UPLOAD_SWEEP_JOB,
        ats_workers::webhooks::RECOVERY_JOB,
        ats_workers::webhooks::RETENTION_JOB,
        ats_workers::talent_jobs::SWEEP_JOB,
        ats_core::imports::jobs::SWEEP_JOB,
        "pipeline.stage_entry_recovery",
        ats_workers::offers::RECOVERY_JOB,
        ats_workers::scheduling::SWEEP_JOB,
        "fit.reconcile_rescore_runs",
        "fit.reconcile_embedding_digests",
        ats_core::spam::network::SWEEP_QUEUE,
    ] {
        inputs.insert(queue, empty());
    }
    inputs
}

/// An interviewer that is available, so that the workers register its jobs.
#[derive(Debug)]
struct AvailableInterviewer;

impl AiInterviewer for AvailableInterviewer {
    fn available(&self) -> bool {
        true
    }

    fn staff<'a>(
        &'a self,
        _: &'a StaffPrincipal,
        _: BusinessUnitId,
        _: StaffOperation,
    ) -> BoxFuture<'a, Result<StaffResult, Error>> {
        Box::pin(async { Err(Error::Disabled) })
    }

    fn room<'a>(
        &'a self,
        _: RoomLink,
        _: RoomOperation,
    ) -> BoxFuture<'a, Result<RoomResult, Error>> {
        Box::pin(async { Err(Error::Disabled) })
    }

    fn deliver_opt_out<'a>(&'a self, _: OptOutNotice) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async { Err(Error::Disabled) })
    }
}

/// Protected assessment workers opt in separately from the two-role startup inventory.
#[test]
fn protected_assessment_queue_inputs_hold_only_ids_and_issuance_numbers() {
    use ats_core::queue::{AssessmentFinalization, AssessmentInvitation, OrdinaryQueue};
    let organization_id = Uuid::new_v4();
    let submission_id = Uuid::new_v4();
    let inputs = [
        (
            "assessments.invitation_email",
            json!(AssessmentInvitation {
                organization_id,
                submission_id,
                signing_generation: 1,
                link_version: 1,
            }),
        ),
        (
            "assessments.finalize",
            json!(AssessmentFinalization {
                organization_id,
                submission_id
            }),
        ),
        ("assessments.sweep", json!({})),
        ("assessments.overdue", json!({})),
    ];
    for (queue, (name, input)) in OrdinaryQueue::ASSESSMENTS.into_iter().zip(inputs) {
        assert_eq!(queue.name(), name);
        assert!(ids_only(&input));
        assert!(!OrdinaryQueue::ALL.contains(&queue));
    }
}

/// Whether a queue input holds only IDs and numbers: no free text, so no personal data.
fn ids_only(input: &Value) -> bool {
    match input {
        Value::Null | Value::Number(_) | Value::Bool(_) => true,
        // The words that are no ID: which interview message or notice to send, what to tell
        // Google, and the public address of a job page, which ends in the job's ID.
        Value::String(text) => {
            Uuid::parse_str(text).is_ok()
                || serde_json::from_value::<IndexingAction>(input.clone()).is_ok()
                || text
                    .strip_prefix(&format!("{ORIGIN}/careers/acme/jobs/"))
                    .is_some_and(|job| Uuid::parse_str(job).is_ok())
                || serde_json::from_value::<SchedulingMessage>(input.clone()).is_ok()
        }
        Value::Array(items) => items.iter().all(ids_only),
        Value::Object(fields) => fields.values().all(ids_only),
    }
}

#[tokio::test]
async fn serve_runs_the_job_workers_with_the_documented_two_role_grants() {
    let logs = CapturedLogs::default();
    let _capture = logs.install();
    let suffix = Uuid::new_v4().simple().to_string()[..12].to_owned();
    let owner = Login::new("serve_owner", &suffix);
    let api = Login::new("serve_api", &suffix);
    // Dropped last: after the test database, which the roles' pools and the API still use.
    let _roles = RoleGuard {
        admin: admin_options(),
        roles: vec![api.role.clone(), owner.role.clone()],
    };
    let test_db = TestDatabase::create().await;
    create_logins(&test_db, &owner, &api).await;

    // The guide, in order: default privileges, `migrate` as the owner, the grants.
    let mut owner_conn = PgConnection::connect_with(&owner.options(&test_db))
        .await
        .expect("connect as the owner role");
    let default_privileges = documented_sql("ALTER DEFAULT PRIVILEGES FOR ROLE talvoro_owner");
    apply_grants(&mut owner_conn, &default_privileges, &owner.role, &api.role).await;
    let migrated = Command::new(env!("CARGO_BIN_EXE_ats-api"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("DATABASE_URL", owner.url(&test_db))
        .arg("migrate")
        .output()
        .expect("run ats-api migrate");
    assert!(
        migrated.status.success(),
        "ats-api migrate as the owner role: {}",
        String::from_utf8_lossy(&migrated.stderr)
    );
    // The default privileges alone reach what the migrations created.
    assert!(
        may_draw_identity_order(&mut owner_conn, &api.role).await,
        "the default privileges give the API role the sequence of phone proofs"
    );
    let public = documented_sql("ON ALL TABLES IN SCHEMA public TO");
    let queue = documented_sql("GRANT USAGE ON SCHEMA underway TO");
    // Twice: an upgrade runs them again.
    for _ in 0..2 {
        apply_grants(&mut owner_conn, &public, &owner.role, &api.role).await;
        apply_grants(&mut owner_conn, &queue, &owner.role, &api.role).await;
    }
    assert_queue_privileges(&mut owner_conn, &api.role).await;
    assert_sequence_privileges(&mut owner_conn, &api.role).await;

    let owner_pool = ats_core::db::connect(&owner.settings(&test_db))
        .await
        .unwrap();
    let created = bootstrap(
        &owner_pool,
        std::sync::Arc::new(Argon2Passwords::new()),
        BootstrapInput {
            org_slug: format!("two-role-{suffix}"),
            org_name: "Two Role Inc.".to_owned(),
            country: "BR".to_owned(),
            owner_email: format!("owner-{suffix}@example.com"),
            owner_name: "Owner Name".to_owned(),
            password: Secret::new("owner password long".to_owned()),
        },
        jiff::Timestamp::now(),
    )
    .await
    .expect("bootstrap");

    // Email, storage, screening and an AI provider configured, so that `serve` registers every
    // optional queue and starts its workers. Nothing here calls the provider.
    let storage_root = tempfile::tempdir().expect("storage directory");
    let screening_key = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
    let mut config = ApiConfig::from_lookup(|name| match name {
        "DATABASE_URL" => Some(api.url(&test_db)),
        "IDENTITY_DIGEST_KEY" => Some(testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "OFFER_LINK_KEY" => Some(testing::TEST_OFFER_LINK_KEY.to_owned()),
        "SPAM_NETWORK_KEY" => Some(testing::TEST_SPAM_NETWORK_KEY.to_owned()),
        "SCHEDULING_LINK_KEY" => Some(testing::TEST_SCHEDULING_LINK_KEY.to_owned()),
        "TALENT_SEARCH_CURSOR_KEY" => Some(testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned()),
        "VEYTOR_MIGRATE_ON_START" => Some("false".to_owned()),
        "PUBLIC_ORIGIN" => Some(ORIGIN.to_owned()),
        "EMAIL_BACKEND" => Some("smtp".to_owned()),
        "EMAIL_FROM" => Some("jobs@example.com".to_owned()),
        "SMTP_HOST" => Some("localhost".to_owned()),
        "STORAGE_BACKEND" => Some("local".to_owned()),
        "STORAGE_LOCAL_ROOT" => Some(storage_root.path().display().to_string()),
        "STORAGE_SIGNING_KEY" => Some("test-signing-key-0123456789abcdef".to_owned()),
        "SCREENING_PAGE_TOKEN_KEY" | "SCREENING_HASH_KEY" => Some(screening_key.clone()),
        "LLM_PROVIDER" => Some("ollama".to_owned()),
        "LLM_MODEL" => Some("test-model".to_owned()),
        _ => None,
    })
    .expect("config");
    config.database = api.settings(&test_db);
    let prepared = PreparedApi::prepare(&config)
        .await
        .expect("prepare as the API role")
        .with_extensions(Extensions {
            interviewer: std::sync::Arc::new(AvailableInterviewer),
            ..Extensions::community()
        });

    change_email_with_a_resume(&prepared, &owner_pool, &created, &suffix).await;
    keep_and_erase_a_phone_number(&prepared, &owner_pool, &created).await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let mut server = tokio::spawn(prepared.serve(listener, async move {
        let _ = stopped.await;
    }));

    let finished = old_finished_task(&owner_pool).await;

    // A job queued as the API role runs to its end on the served workers.
    let api_pool = ats_core::db::connect(&config.database).await.unwrap();
    let noop = ats_workers::noop_job(api_pool.clone())
        .await
        .expect("register a queue as the API role");
    noop.enqueue(&ats_workers::Noop {}).await.expect("enqueue");
    enqueue_queue_upkeep(&api_pool).await;
    tokio::select! {
        ended = &mut server => panic!("serve ended: {ended:?}"),
        () = async {
            wait_until_a_task_succeeded(&owner_pool, ats_workers::NOOP_JOB).await;
            // The purge that the email change queued.
            wait_until_a_task_succeeded(&owner_pool, PURGE_AI_DERIVED_QUEUE).await;
            wait_until_a_task_succeeded(&owner_pool, QUEUE_UPKEEP_JOB).await;
        } => {}
    }
    stop.send(()).expect("the server is running");
    server.await.expect("join").expect("serve");
    api_pool.close().await;
    assert!(!task_exists(&owner_pool, finished).await, "the cleanup ran");

    let known = queue_inputs();
    for (queue, input) in &known {
        assert!(ids_only(input), "{queue}: {input}");
    }
    let registered: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM underway.task_queue WHERE name <> 'test.finished'
             ORDER BY name COLLATE \"C\"",
    )
    .fetch_all(&owner_pool)
    .await
    .unwrap();
    assert_eq!(registered, known.keys().copied().collect::<Vec<_>>());
    let stored: Vec<Value> = sqlx::query_scalar(
        "SELECT input FROM underway.task UNION ALL SELECT input FROM underway.task_schedule",
    )
    .fetch_all(&owner_pool)
    .await
    .unwrap();
    assert!(!stored.is_empty());
    for input in &stored {
        assert!(ids_only(input), "{input}");
    }

    // A worker logs a refused statement, or the failed task that hid it, and goes on.
    let logs = logs.contents();
    for refused in ["permission denied", "Task execution encountered an error"] {
        assert!(!logs.contains(refused), "{logs}");
    }
    owner_pool.close().await;
    owner_conn.close().await.unwrap();
}

/// An installation that was upgraded and has not run the queue's grants again.
#[tokio::test]
async fn serve_without_the_delete_grant_runs_its_jobs_and_names_the_grant() {
    let logs = CapturedLogs::default();
    let _capture = logs.install();
    let suffix = Uuid::new_v4().simple().to_string()[..12].to_owned();
    let owner = Login::new("serve_owner", &suffix);
    let api = Login::new("serve_api", &suffix);
    let _roles = RoleGuard {
        admin: admin_options(),
        roles: vec![api.role.clone(), owner.role.clone()],
    };
    let test_db = TestDatabase::create().await;
    create_logins(&test_db, &owner, &api).await;
    let mut owner_conn = PgConnection::connect_with(&owner.options(&test_db))
        .await
        .expect("connect as the owner role");
    let default_privileges = documented_sql("ALTER DEFAULT PRIVILEGES FOR ROLE talvoro_owner");
    apply_grants(&mut owner_conn, &default_privileges, &owner.role, &api.role).await;
    let owner_pool = ats_core::db::connect(&owner.settings(&test_db))
        .await
        .unwrap();
    ats_core::db::migrate(&owner_pool).await.expect("migrate");
    for marker in [
        "ON ALL TABLES IN SCHEMA public TO",
        "GRANT USAGE ON SCHEMA underway TO",
    ] {
        let sql = documented_sql(marker);
        apply_grants(&mut owner_conn, &sql, &owner.role, &api.role).await;
    }
    sqlx::raw_sql(&format!(
        r#"REVOKE DELETE ON underway.task FROM "{}""#,
        api.role
    ))
    .execute(&mut owner_conn)
    .await
    .unwrap();

    let mut config = ApiConfig::from_lookup(|name| match name {
        "DATABASE_URL" => Some(api.url(&test_db)),
        "IDENTITY_DIGEST_KEY" => Some(testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "OFFER_LINK_KEY" => Some(testing::TEST_OFFER_LINK_KEY.to_owned()),
        "SPAM_NETWORK_KEY" => Some(testing::TEST_SPAM_NETWORK_KEY.to_owned()),
        "SCHEDULING_LINK_KEY" => Some(testing::TEST_SCHEDULING_LINK_KEY.to_owned()),
        "TALENT_SEARCH_CURSOR_KEY" => Some(testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned()),
        "VEYTOR_MIGRATE_ON_START" => Some("false".to_owned()),
        _ => None,
    })
    .expect("config");
    config.database = api.settings(&test_db);
    let prepared = PreparedApi::prepare(&config)
        .await
        .expect("prepare as the API role");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let mut server = tokio::spawn(prepared.serve(listener, async move {
        let _ = stopped.await;
    }));
    let finished = old_finished_task(&owner_pool).await;
    let api_pool = ats_core::db::connect(&config.database).await.unwrap();
    enqueue_queue_upkeep(&api_pool).await;
    let noop = ats_workers::noop_job(api_pool.clone()).await.expect("job");
    noop.enqueue(&ats_workers::Noop {}).await.expect("enqueue");
    tokio::select! {
        ended = &mut server => panic!("serve ended: {ended:?}"),
        () = async {
            wait_until_a_task_succeeded(&owner_pool, QUEUE_UPKEEP_JOB).await;
            wait_until_a_task_succeeded(&owner_pool, ats_workers::NOOP_JOB).await;
        } => {}
    }
    stop.send(()).expect("the server is running");
    server.await.expect("join").expect("serve");
    api_pool.close().await;

    assert!(task_exists(&owner_pool, finished).await);
    let logs = logs.contents();
    assert!(
        logs.contains("the database role needs DELETE on underway.task"),
        "{logs}"
    );
    assert!(
        !logs.contains("Task execution encountered an error"),
        "{logs}"
    );
    owner_pool.close().await;
    owner_conn.close().await.unwrap();
}

async fn enqueue_queue_upkeep(pool: &PgPool) {
    queue_upkeep_job(pool.clone())
        .await
        .expect("register the queue as the API role")
        .enqueue(&UpkeepQueue {})
        .await
        .expect("enqueue");
}

/// A succeeded task past its time to live, in a queue without a schedule.
async fn old_finished_task(owner_pool: &PgPool) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "WITH queue AS (INSERT INTO underway.task_queue (name) VALUES ('test.finished'))
         INSERT INTO underway.task (id, task_queue_name, input, state, created_at)
         VALUES ($1, 'test.finished', 'null', 'succeeded', now() - interval '15 days')",
    )
    .bind(id)
    .execute(owner_pool)
    .await
    .expect("insert a finished task");
    id
}

async fn task_exists(owner_pool: &PgPool, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM underway.task WHERE id = $1)")
        .bind(id)
        .fetch_one(owner_pool)
        .await
        .expect("read the task")
}

/// A candidate with a resume changes their email as the API role, with no `500`.
async fn change_email_with_a_resume(
    prepared: &PreparedApi,
    owner_pool: &PgPool,
    created: &ats_core::auth::bootstrap::Bootstrapped,
    suffix: &str,
) {
    let now = jiff::Timestamp::now();
    let candidate = testing::insert_candidate(
        owner_pool,
        created.organization_id,
        created.business_unit_id,
        created.owner_id,
        "Ana Example",
        &format!("ana-{suffix}@example.com"),
        now,
    )
    .await;
    let mut tx = owner_pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(created.organization_id.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    // Held for review, so no parse reads it: the file does not exist. The email change still
    // queues the purge.
    sqlx::query(
        "INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id,
             kind, object_key, content_kind, size_bytes, sha256, created_at, channel,
             review_status)
         VALUES (gen_random_uuid(), $1, $2, $3::uuid, 'resume', 'key/resume', 'pdf', 10,
             repeat('a', 64), now(), 'api_upload', 'pending_review')",
    )
    .bind(created.organization_id.as_uuid())
    .bind(created.business_unit_id.as_uuid())
    .bind(candidate.to_string())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let staff =
        testing::insert_session(owner_pool, created.organization_id, created.owner_id, now).await;
    let path = format!(
        "/v1/business-units/{}/candidates/{candidate}",
        created.business_unit_id
    );
    let changed = common::call(
        &prepared.router(),
        "PATCH",
        &path,
        staff.cookie_value(),
        Some(json!({ "email": format!("ana-new-{suffix}@example.com") })),
    )
    .await;
    assert_eq!(changed.status, 200, "{}", changed.text);
}

/// Staff store, change, and enroll a candidate's phone number and then erase the candidate, all
/// as the API role. Each step draws from the order sequence of phone proofs.
async fn keep_and_erase_a_phone_number(
    prepared: &PreparedApi,
    owner_pool: &PgPool,
    created: &ats_core::auth::bootstrap::Bootstrapped,
) {
    let now = jiff::Timestamp::now();
    let staff =
        testing::insert_session(owner_pool, created.organization_id, created.owner_id, now).await;
    let candidates = format!("/v1/business-units/{}/candidates", created.business_unit_id);
    let router = prepared.router();
    let call = async |method: &str, path: &str, body: Value| {
        common::call(&router, method, path, staff.cookie_value(), Some(body)).await
    };

    let added = call(
        "POST",
        &candidates,
        json!({ "full_name": "Bia Example", "phone": "+5511987650101" }),
    )
    .await;
    assert_eq!(added.status, 201, "{}", added.text);
    let candidate = format!("{candidates}/{}", added.json()["id"].as_str().unwrap());

    let changed = call("PATCH", &candidate, json!({ "phone": "+5511987650102" })).await;
    assert_eq!(changed.status, 200, "{}", changed.text);

    let enrolled = call(
        "POST",
        &format!("{candidate}/phone-enrollment"),
        json!({
            "identity_checked": true,
            "phone_checked": true,
            "phone_revision": changed.json()["phone_revision"],
            "received_on": now.to_zoned(jiff::tz::TimeZone::UTC).date().to_string(),
            "received_via": "in_person",
        }),
    )
    .await;
    assert_eq!(enrolled.status, 200, "{}", enrolled.text);

    let erased = call(
        "POST",
        &format!("{candidate}/erasure"),
        json!({ "confirm": true }),
    )
    .await;
    assert_eq!(erased.status, 200, "{}", erased.text);
}

async fn may_draw_identity_order(owner: &mut PgConnection, api: &str) -> bool {
    sqlx::query_scalar("SELECT has_sequence_privilege($1, 'public.identity_order_seq', 'USAGE')")
        .bind(api)
        .fetch_one(owner)
        .await
        .unwrap()
}

/// The API role draws from every sequence of `public`, later ones included, and sets none.
async fn assert_sequence_privileges(owner: &mut PgConnection, api: &str) {
    let wrong: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_class c
         WHERE c.relkind = 'S' AND c.relnamespace = 'public'::regnamespace
           AND (NOT has_sequence_privilege($1, c.oid, 'USAGE')
                OR has_sequence_privilege($1, c.oid, 'UPDATE'))
         ORDER BY 1",
    )
    .bind(api)
    .fetch_all(owner)
    .await
    .unwrap();
    assert_eq!(wrong, Vec::<String>::new());
}

async fn wait_until_a_task_succeeded(owner_pool: &PgPool, queue: &str) {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut poll = tokio::time::interval(Duration::from_millis(25));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            poll.tick().await;
            let done: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM underway.task
                                WHERE task_queue_name = $1 AND state = 'succeeded')",
            )
            .bind(queue)
            .fetch_one(owner_pool)
            .await
            .expect("read the task");
            if done {
                return;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the served workers ran the job of {queue}"));
}

/// The API role uses the queue schema and holds exactly [`QUEUE_PRIVILEGES`] on its tables.
async fn assert_queue_privileges(owner: &mut PgConnection, api: &str) {
    let (usage, create): (bool, bool) = sqlx::query_as(
        "SELECT has_schema_privilege($1, 'underway', 'USAGE'),
                has_schema_privilege($1, 'underway', 'CREATE')",
    )
    .bind(api)
    .fetch_one(&mut *owner)
    .await
    .unwrap();
    assert_eq!((usage, create), (true, false));
    let held: Vec<(String, Vec<String>)> = sqlx::query_as(
        "SELECT c.relname::text, ARRAY(
             SELECT p FROM unnest(ARRAY['SELECT','INSERT','UPDATE','DELETE','TRUNCATE',
                                        'REFERENCES','TRIGGER']) WITH ORDINALITY AS u(p, n)
             WHERE has_table_privilege($1, c.oid, p) ORDER BY n)
         FROM pg_class c WHERE c.relnamespace = 'underway'::regnamespace AND c.relkind = 'r'
         ORDER BY c.relname COLLATE \"C\"",
    )
    .bind(api)
    .fetch_all(&mut *owner)
    .await
    .unwrap();
    let expected: Vec<(String, Vec<String>)> = QUEUE_PRIVILEGES
        .iter()
        .map(|(table, held)| {
            (
                (*table).to_owned(),
                held.iter().map(|p| (*p).to_owned()).collect(),
            )
        })
        .collect();
    assert_eq!(held, expected);
}
