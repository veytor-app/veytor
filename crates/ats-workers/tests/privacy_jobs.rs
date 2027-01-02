//! The privacy jobs on a real PostgreSQL 17 queue (consent and privacy spec §7.6, §7.8): the
//! daily `privacy.retention_sweep` enqueues one `privacy.sweep_organization` per organization
//! with due work, with the organization's ID only, each of those erases in its own tenant scope,
//! and `Workers::start_with` records the sweep's schedule.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::candidates::{CandidateDraft, ValidationContext, validate};
use ats_core::country_packs::{CountryCode, NoticeLocale};
use ats_core::db;
use ats_core::email::{BoxFuture, RecordingEmailSender};
use ats_core::identity::channel::{
    CodeChannel, CodeMessage, CodeSendError, RecordingCodeChannel, Sent,
};
use ats_core::identity::notice::NoticeLane;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::privacy::audit::Actor;
use ats_core::privacy::erasure::Erasure;
use ats_core::privacy::jobs::{self, RETENTION_SWEEP_JOB, RetentionSweep, SWEEP_ORGANIZATION_JOB};
use ats_core::privacy::notice::{self, AuditContext, Dispatcher, PhoneChannel};
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::{self, TestDatabase};
use ats_workers::{WorkerSettings, Workers, retention_sweep_schedule};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;

const ORIGIN: &str = "https://ats.veytor.test";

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
    use ats_core::privacy::audit::ContactKey;
    use ats_core::privacy::key_notices;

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
    let origin = ORIGIN;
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
    let job = ats_workers::sweep_pipeline_events_job(
        pool.clone(),
        Arc::new(ats_core::ai::SystemClock),
        None,
    )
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
async fn the_every_minute_sweep_settles_due_portal_email_intents() {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let now: Timestamp = "2026-12-01T12:00:00Z".parse().unwrap();
    let (org, unit) = testing::create_organization(&pool, "intents").await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO portal_email_intents (id, organization_id, business_unit_id,
         candidate_id, kind, created_at)
         VALUES ('{}', '{org}', '{unit}', '{}', 'sign_in_link', '2026-12-01T10:00:00Z')",
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        ),
    )
    .await;
    tx.commit().await.unwrap();
    let job =
        ats_workers::sweep_pipeline_events_job(pool.clone(), Arc::new(ManualClock::new(now)), None)
            .await
            .unwrap();
    job.enqueue(&ats_workers::SweepPipelineEvents {})
        .await
        .unwrap();

    assert!(job.worker().process_next_task().await.unwrap().is_some());

    assert!(
        testing::snapshot(&pool, "portal_email_intents")
            .await
            .is_empty()
    );
    let audit = testing::snapshot(&pool, "audit_logs").await;
    assert_eq!(
        audit
            .iter()
            .filter(|row| row.contains("\"portal.link_send_unknown\""))
            .count(),
        1
    );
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

/// The recording channel behind a provider that can be down, when it refuses every send.
#[derive(Debug, Default)]
struct Provider {
    accepted: RecordingCodeChannel,
    down: AtomicBool,
}

impl CodeChannel for Provider {
    fn is_configured(&self, _organization: OrganizationId) -> bool {
        true
    }

    fn send_code(
        &self,
        organization: OrganizationId,
        destination: &str,
        locale: NoticeLocale,
        message: &CodeMessage,
        challenge_id: uuid::Uuid,
    ) -> BoxFuture<'_, Result<Sent, CodeSendError>> {
        if self.down.load(Ordering::SeqCst) {
            self.accepted.fail_next(CodeSendError::NotSent);
        }
        self.accepted
            .send_code(organization, destination, locale, message, challenge_id)
    }
}

/// A candidate with a scheduled erasure that is due, one whose retention ended, and one of each
/// kind of pending privacy notice (email and phone), with the daily and the organization job.
struct SkipWorld {
    _db: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    scheduled: CandidateId,
    expired: CandidateId,
    email: Arc<RecordingEmailSender>,
    phone: Arc<Provider>,
    daily: jobs::RetentionSweepJob,
    sweep: jobs::SweepOrganizationJob,
}

impl SkipWorld {
    async fn new() -> Self {
        let db = TestDatabase::create().await;
        let pool = db::connect(&db.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let now: Timestamp = "2026-12-01T03:00:00Z".parse().unwrap();
        let clock = Arc::new(ManualClock::new(now));
        let keys = testing::digest_keys();
        let (org, unit) = testing::create_organization(&pool, "skipped").await;
        let owner =
            testing::insert_user(&pool, org, "owner@example.test", OrgRole::Owner, None).await;
        let scheduled = testing::insert_candidate(
            &pool,
            org,
            unit,
            owner,
            "Scheduled",
            "scheduled@example.test",
            now - SignedDuration::from_hours(400 * 24),
        )
        .await;
        let expired = testing::insert_candidate(
            &pool,
            org,
            unit,
            owner,
            "Expired",
            "expired@example.test",
            now - SignedDuration::from_hours(400 * 24),
        )
        .await;
        let mut tx = testing::tenant_tx(&pool, org).await;
        testing::execute_plain(
            &mut tx,
            &format!(
                "INSERT INTO privacy_requests (id, organization_id, business_unit_id,
                 candidate_id, kind, status, requested_by, due_at, execute_after, created_at)
                 VALUES ('{}', '{org}', '{unit}', '{scheduled}', 'erasure', 'scheduled',
                 'candidate', '{now}', '{now}', '{now}')",
                uuid::Uuid::new_v4()
            ),
        )
        .await;
        // Past its legal hold, but kept: only the scheduled request makes this candidate due.
        testing::execute_plain(
            &mut tx,
            &format!(
                "UPDATE candidates SET retention_until = '2030-01-01Z' WHERE id = '{scheduled}'"
            ),
        )
        .await;
        let audit = AuditContext {
            actor: Actor::User(owner),
            trace_id: None,
        };
        for (email, phone, channel) in [
            (Some("notice@example.test"), None, PhoneChannel::None),
            (None, Some("+14155550123"), PhoneChannel::Configured),
        ] {
            let valid = validate(
                CandidateDraft {
                    full_name: "Pending Notice".to_owned(),
                    email: email.map(str::to_owned),
                    phone: phone.map(str::to_owned),
                    phone_country_code: None,
                    tax_id: None,
                    linkedin_url: None,
                    postal_code: None,
                    country_code: None,
                    locale: None,
                },
                &ValidationContext {
                    organization: org,
                    unit_country: CountryCode::parse("US").unwrap(),
                    keys: &keys,
                },
            )
            .unwrap();
            let created = repo::candidates::create(
                &mut tx,
                &keys,
                unit,
                CandidateId::new(),
                &valid,
                CreatedBy::User(owner),
                now,
                now,
            )
            .await
            .unwrap();
            notice::on_created(
                &mut tx,
                &keys,
                unit,
                created.id,
                valid.email.as_deref(),
                channel,
                Some(ORIGIN),
                &audit,
                now,
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();

        let email = Arc::new(RecordingEmailSender::new());
        let phone = Arc::new(Provider::default());
        let sweep = jobs::sweep_organization_job(
            Erasure::new(pool.clone(), keys.clone()),
            clock.clone(),
            Some(Dispatcher {
                pool: pool.clone(),
                keys,
                sender: email.clone(),
                clock: clock.clone(),
                public_origin: ORIGIN.to_owned(),
                trusted_origins: Vec::new(),
                recovery_origin: None,
            }),
            Some(NoticeLane {
                outreach_hash: None,
                channel: phone.clone(),
                clock: clock.clone(),
                origin: ORIGIN.to_owned(),
                stages: std::sync::Arc::new(ats_core::queue::NoStageEntry),
            }),
        )
        .await
        .unwrap();
        let recovery = jobs::recover_key_notices_job(pool.clone(), clock.clone())
            .await
            .unwrap();
        let daily = jobs::retention_sweep_job(pool.clone(), sweep.clone(), recovery, clock)
            .await
            .unwrap();
        Self {
            _db: db,
            pool,
            org,
            unit,
            scheduled,
            expired,
            email,
            phone,
            daily,
            sweep,
        }
    }

    /// Whether the one phone notice row has used `attempts` sends and is in `delivery`.
    async fn assert_phone_notice(&self, attempts: u8, delivery: &str) {
        let rows = testing::snapshot(&self.pool, "privacy_notices").await;
        assert_eq!(rows.len(), 1);
        for field in [
            format!("\"send_attempts\":{attempts},"),
            format!("\"delivery\":\"{delivery}\""),
        ] {
            assert!(rows[0].contains(&field), "{field} not in {}", rows[0]);
        }
    }

    /// Makes the erasure of the scheduled candidate fail with a cancelled statement while
    /// `condition` holds. The sequence counts the tries: a rollback does not take them back.
    async fn fail_scheduled_erasure_while(&self, condition: &str) {
        sqlx::raw_sql(&format!(
            "CREATE SEQUENCE erasure_tries;
             GRANT ALL ON SEQUENCE erasure_tries TO PUBLIC;
             CREATE FUNCTION cancel_erasure() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF NEW.id = '{}' AND NEW.anonymized_at IS NOT NULL THEN
                     IF nextval('erasure_tries') {condition} THEN
                         RAISE EXCEPTION 'cancelled' USING ERRCODE = 'query_canceled';
                     END IF;
                 END IF;
                 RETURN NEW;
             END $$;
             CREATE TRIGGER cancel_erasure BEFORE UPDATE ON candidates
                 FOR EACH ROW EXECUTE FUNCTION cancel_erasure();",
            self.scheduled
        ))
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn run_daily_sweep(&self) {
        self.daily.enqueue(&RetentionSweep {}).await.unwrap();
        assert!(
            self.daily
                .worker()
                .process_next_task()
                .await
                .unwrap()
                .is_some()
        );
    }

    /// Runs the next organization task, then makes its retry, if any, eligible now.
    async fn attempt(&self) -> Option<uuid::Uuid> {
        let task = self.sweep.worker().process_next_task().await.unwrap()?;
        sqlx::query(
            "UPDATE underway.task SET delay = interval '0'
             WHERE task_queue_name = $1 AND id = $2",
        )
        .bind(SWEEP_ORGANIZATION_JOB)
        .bind(*task)
        .execute(&self.pool)
        .await
        .unwrap();
        Some(*task)
    }

    async fn state(&self, task: uuid::Uuid) -> String {
        sqlx::query_scalar(
            "SELECT state::text FROM underway.task WHERE task_queue_name = $1 AND id = $2",
        )
        .bind(SWEEP_ORGANIZATION_JOB)
        .bind(task)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn errors(&self, task: uuid::Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT error_message FROM underway.task_attempt
             WHERE task_queue_name = $1 AND task_id = $2 AND state = 'failed'",
        )
        .bind(SWEEP_ORGANIZATION_JOB)
        .bind(task)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    async fn anonymized(&self, candidate: CandidateId) -> bool {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let found = repo::candidates::get(&mut tx, self.unit, candidate)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        found.anonymized_at.is_some()
    }

    async fn erasure_audits(&self, candidate: CandidateId) -> usize {
        testing::snapshot(&self.pool, "audit_logs")
            .await
            .iter()
            .filter(|row| {
                (row.contains("erasure.completed") || row.contains("retention.anonymized"))
                    && row.contains(&candidate.to_string())
            })
            .count()
    }

    fn assert_both_notices_sent_once(&self) {
        assert_eq!(self.email.sent().len(), 1);
        assert_eq!(self.phone.accepted.sent().len(), 1);
    }
}

const SKIPPED: &str = "sweeping an organization skipped a candidate whose erasure failed";

#[tokio::test]
async fn a_due_erasure_that_fails_once_is_done_by_the_jobs_retry() {
    let world = SkipWorld::new().await;
    world.fail_scheduled_erasure_while("= 1").await;
    world.run_daily_sweep().await;

    let task = world.attempt().await.unwrap();
    assert!(world.anonymized(world.expired).await);
    assert!(!world.anonymized(world.scheduled).await);
    world.assert_both_notices_sent_once();
    let expired_audits = world.erasure_audits(world.expired).await;

    assert_eq!(world.attempt().await, Some(task));
    assert_eq!(world.state(task).await, "succeeded");
    assert!(world.anonymized(world.scheduled).await);
    assert!(world.anonymized(world.expired).await);
    assert_eq!(world.erasure_audits(world.expired).await, expired_audits);
    assert_eq!(world.erasure_audits(world.scheduled).await, 1);
    world.assert_both_notices_sent_once();
    let errors = world.errors(task).await;
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains(SKIPPED), "{errors:?}");
    assert!(!errors[0].contains("example.test") && !errors[0].contains("cancelled"));
}

#[tokio::test]
async fn a_candidate_that_always_fails_ends_the_job_after_its_attempts() {
    let world = SkipWorld::new().await;
    world.fail_scheduled_erasure_while("> 0").await;
    world.phone.down.store(true, Ordering::SeqCst);
    world.run_daily_sweep().await;

    let task = world.attempt().await.unwrap();
    let mut attempts = 1;
    while let Some(next) = world.attempt().await {
        assert_eq!(next, task);
        attempts += 1;
        assert!(attempts <= 5, "the retries are not bounded");
    }
    assert_eq!(attempts, 5);
    assert_eq!(world.state(task).await, "failed");
    assert!(world.anonymized(world.expired).await);
    assert!(!world.anonymized(world.scheduled).await);
    assert_eq!(world.erasure_audits(world.expired).await, 1);
    assert_eq!(world.email.sent().len(), 1);
    assert_eq!(world.errors(task).await.len(), 5);
    // The retries used none of the phone notice's other attempts.
    world.assert_phone_notice(1, "pending").await;

    world.phone.down.store(false, Ordering::SeqCst);
    world.run_daily_sweep().await;
    assert_ne!(world.attempt().await.unwrap(), task);
    world.assert_both_notices_sent_once();
    world.assert_phone_notice(2, "sent").await;
}

#[tokio::test]
async fn a_sweep_without_skipped_candidates_completes_at_its_first_attempt() {
    let world = SkipWorld::new().await;
    world.run_daily_sweep().await;

    let task = world.attempt().await.unwrap();
    assert_eq!(world.state(task).await, "succeeded");
    assert!(world.errors(task).await.is_empty());
    assert!(world.anonymized(world.scheduled).await);
    assert!(world.anonymized(world.expired).await);
    world.assert_both_notices_sent_once();
}

/// The consent predicate reads the minimums from the table (ADR 0012 section 5): the workers
/// install their Country Pack's before they serve.
#[tokio::test]
async fn the_workers_install_the_consent_notice_minimums() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let workers = Workers::start_with(pool.clone(), WorkerSettings::new(testing::digest_keys()))
        .await
        .unwrap();
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM consent_notice_minimums")
        .fetch_one(&pool)
        .await
        .unwrap();
    workers.shutdown().await.unwrap();
    let pack = ats_core::privacy::notice_minimums::country_pack_minimums().len();
    assert_eq!(usize::try_from(stored).unwrap(), pack);
}
