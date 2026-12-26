//! The explanations one process writes at once (resume matching spec §7.7), on the real workers
//! with calls held at the fake provider.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{
    BoxFuture, EndpointSource, FakeProvider, FakeStep, GatewaySettings, ImageFailure, ImageFormat,
    ImageSanitizer, InMemoryUsageStore, LlmGateway, ManualClock, ProviderConfig, ProviderKind,
    StaticCredentialResolver,
};
use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::fit::job::{FitJobs, reset_claims};
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::queue::{EXPLAIN_FIT_QUEUE, EvaluateFitInput, ExplainFitInput, ResumeQueue};
use ats_core::resumes::Extractor;
use ats_core::resumes::job::{Extracted, ExtractionFailure, TextExtractor};
use ats_core::secret::Secret;
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::pipeline::insert_application;
use ats_core::testing::resumes::RecordingResumeQueue;
use ats_core::testing::{self, TestDatabase};
use ats_workers::resume_jobs::{EXPLANATION_CONCURRENCY, ResumeSettings};
use ats_workers::{WorkerSettings, Workers};
use jiff::Timestamp;
use sqlx::PgPool;
use sqlx::postgres::PgListener;
use tokio::sync::Notify;
use uuid::Uuid;

/// The longest a test waits for a call to reach the provider: a bound, not a delay.
const WAIT: Duration = Duration::from_secs(60);

/// The test sends no document to be read.
struct Unused;

impl TextExtractor for Unused {
    fn extract<'a>(
        &'a self,
        _extractor: Extractor,
        _document: &'a [u8],
    ) -> BoxFuture<'a, Result<Extracted, ExtractionFailure>> {
        Box::pin(async { unreachable!("no parse runs") })
    }
}

impl ImageSanitizer for Unused {
    fn sanitize<'a>(
        &'a self,
        _format: ImageFormat,
        _image: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, ImageFailure>> {
        Box::pin(async { unreachable!("no parse runs") })
    }
}

fn gateway(pool: &PgPool, fake: Arc<FakeProvider>, clock: Arc<ManualClock>) -> LlmGateway {
    let settings = GatewaySettings {
        rate_per_minute: u32::MAX,
        monthly_token_budget: u64::MAX / 4,
        ..GatewaySettings::default()
    };
    let config = ProviderConfig {
        provider: ProviderKind::Fake,
        base_url: None,
        endpoint_source: EndpointSource::Operator,
        model: "fake-model".to_owned(),
        api_key: Secret::default(),
        embedding_model: Some("fake-embed".to_owned()),
        account_generation: None,
    };
    LlmGateway::new(
        settings,
        Arc::new(StaticCredentialResolver::new(config)),
        Arc::new(InMemoryUsageStore::new()),
        clock,
    )
    .with_provider(fake)
    .with_authorization_pool(pool.clone())
}

async fn run(pool: &PgPool, sql: &str) {
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    sqlx::raw_sql(sql).execute(&mut *tx).await.expect("the SQL");
    tx.commit().await.expect("commit");
}

/// A scored application of its own candidate and job, ready to be explained.
async fn scored(
    fit: &FitJobs,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    number: usize,
    now: Timestamp,
) -> ExplainFitInput {
    let pool = &fit.pool;
    let email = format!("candidate{number}@acme.test");
    let candidate =
        testing::insert_candidate(pool, org, unit, owner, "Ana Souza", &email, now).await;
    let application = insert_application(pool, org, unit, candidate, owner, now).await;
    let grant = append_consent(
        pool,
        org,
        unit,
        candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        now,
    )
    .await
    .id
    .as_uuid();
    let (org_id, unit_id) = (org.as_uuid(), unit.as_uuid());
    let (candidate, job, application) = (
        candidate.as_uuid(),
        application.job_id,
        application.application_id,
    );
    let document = Uuid::new_v4();
    run(
        pool,
        &format!(
            "UPDATE jobs SET status = 'open', opened_at = now(), requirements_json =
                 jsonb_set(requirements_json, '{{criteria}}',
                     '[{{\"id\":\"{criterion}\",\"name\":\"Rust\",\"weight\":100}}]'::jsonb)
             WHERE id = '{job}';
             INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, application_id, kind, object_key, content_kind, size_bytes,
                 sha256, created_at, channel, review_status)
             VALUES ('{document}', '{org_id}', '{unit_id}', '{candidate}', '{application}',
                 'resume', 'org/{org_id}/resumes/{document}', 'pdf', 10,
                 encode(sha256(convert_to('{document}', 'UTF8')), 'hex'), clock_timestamp(),
                 'staff_upload', 'accepted');
             INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, source_text,
                 source_text_sha256, parsed_profile_json, consent_grant_id, received_on,
                 created_at, completed_at)
             VALUES (gen_random_uuid(), '{org_id}', '{unit_id}', '{candidate}', '{document}',
                 'succeeded', 'pdf_text', 'rp1', 'Rust', sha256(convert_to('Rust', 'UTF8')),
                 '{{\"version\":1,\"positions\":[],\"skills\":[],\"languages\":[]}}'::jsonb,
                 '{grant}', '2026-12-01', clock_timestamp(), clock_timestamp())",
            criterion = Uuid::from_u128(1),
        ),
    )
    .await;
    fit.evaluate(EvaluateFitInput {
        organization_id: org_id,
        business_unit_id: unit_id,
        application_id: application,
        in_bulk: false,
    })
    .await
    .expect("the evaluation");
    ExplainFitInput {
        organization_id: org_id,
        business_unit_id: unit_id,
        application_id: application,
    }
}

/// Waits until `workers` job workers listen for new tasks, on what the database reports.
async fn listening(pool: &PgPool, workers: usize) {
    let expected = i64::try_from(workers).expect("a count");
    tokio::time::timeout(WAIT, async {
        while sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND state = 'idle'
               AND query LIKE 'LISTEN%underway_shutdown%task_change%'",
        )
        .fetch_one(pool)
        .await
        .expect("pg_stat_activity")
            < expected
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the workers listen");
}

/// Waits until `tasks` explanation tasks run, on what the database reports.
async fn running(pool: &PgPool, tasks: i64) {
    tokio::time::timeout(WAIT, async {
        while sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM underway.task
             WHERE task_queue_name = $1 AND state = 'in_progress'",
        )
        .bind(EXPLAIN_FIT_QUEUE)
        .fetch_one(pool)
        .await
        .expect("the tasks")
            < tasks
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the tasks run");
}

#[tokio::test]
async fn three_applications_are_explained_at_once_and_a_fourth_waits() {
    assert_eq!(EXPLANATION_CONCURRENCY, 3);
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    sqlx::raw_sql(common::DONE_TRIGGER)
        .execute(&pool)
        .await
        .expect("the completion trigger");
    let mut done = PgListener::connect_with(&pool).await.expect("listener");
    done.listen(common::DONE_CHANNEL).await.expect("listen");

    let now = Timestamp::now();
    let clock = Arc::new(ManualClock::new(now).holding(Duration::from_secs(60)));
    let fake = Arc::new(FakeProvider::new());
    let gateway = gateway(&pool, fake.clone(), clock.clone());
    let fit = FitJobs {
        pool: pool.clone(),
        keys: testing::digest_keys(),
        gateway: gateway.clone(),
        queue: Arc::new(RecordingResumeQueue::default()),
        clock,
        lock_timeout: Duration::from_secs(10),
    };
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let owner = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    let mut inputs = Vec::new();
    for number in 0..=EXPLANATION_CONCURRENCY {
        inputs.push(scored(&fit, org, unit, owner, number, now).await);
    }

    let calls: Vec<(Arc<Notify>, Arc<Notify>)> = inputs
        .iter()
        .map(|_| {
            let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
            fake.script(FakeStep::Gated {
                output: r#"{"items":[]}"#.to_owned(),
                started: started.clone(),
                release: release.clone(),
            });
            (started, release)
        })
        .collect();

    let mut settings = WorkerSettings::new(testing::digest_keys());
    settings.resumes = Some(ResumeSettings {
        gateway,
        extractor: Arc::new(Unused),
        images: Arc::new(Unused),
        lock_timeout: Duration::from_secs(10),
    });
    let workers = Workers::start_with(pool.clone(), settings)
        .await
        .expect("start workers");
    // A task enqueued before its worker listens is left to the worker's poll.
    listening(&pool, workers.jobs().len()).await;
    let queues = workers.resumes().expect("the resume workers").queues();
    let mut connection = pool.acquire().await.expect("a connection");
    for input in &inputs {
        queues
            .explain_fit(&mut connection, input)
            .await
            .expect("enqueue");
    }
    drop(connection);

    for (started, _) in &calls[..EXPLANATION_CONCURRENCY] {
        tokio::time::timeout(WAIT, started.notified())
            .await
            .expect("a call starts while the others are held");
    }
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task WHERE task_queue_name = $1 AND state = 'pending'",
    )
    .bind(EXPLAIN_FIT_QUEUE)
    .fetch_one(&pool)
    .await
    .expect("the tasks");
    assert_eq!(waiting, 1);

    calls[0].1.notify_one();
    tokio::time::timeout(WAIT, calls[EXPLANATION_CONCURRENCY].0.notified())
        .await
        .expect("the fourth starts once a call ended");
    for (_, release) in &calls[1..] {
        release.notify_one();
    }
    for _ in &inputs {
        assert_eq!(
            common::done_of(&mut done, EXPLAIN_FIT_QUEUE).await,
            format!("{EXPLAIN_FIT_QUEUE}:succeeded")
        );
    }
    workers.shutdown().await.expect("workers stop");
    pool.close().await;
}

/// A request by staff deletes the claim of a call in flight, so only the turns of the worker
/// keep the task that follows it from paying again.
#[tokio::test]
async fn a_second_task_of_an_application_waits_for_the_call_of_the_first() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    sqlx::raw_sql(common::DONE_TRIGGER)
        .execute(&pool)
        .await
        .expect("the completion trigger");
    let mut done = PgListener::connect_with(&pool).await.expect("listener");
    done.listen(common::DONE_CHANNEL).await.expect("listen");

    let now = Timestamp::now();
    let clock = Arc::new(ManualClock::new(now).holding(Duration::from_secs(60)));
    let fake = Arc::new(FakeProvider::new());
    let gateway = gateway(&pool, fake.clone(), clock.clone());
    let fit = FitJobs {
        pool: pool.clone(),
        keys: testing::digest_keys(),
        gateway: gateway.clone(),
        queue: Arc::new(RecordingResumeQueue::default()),
        clock,
        lock_timeout: Duration::from_secs(10),
    };
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let owner = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    let held = scored(&fit, org, unit, owner, 0, now).await;
    let other = scored(&fit, org, unit, owner, 1, now).await;
    // One more than the calls expected, for the one a second task would make.
    let calls: Vec<(Arc<Notify>, Arc<Notify>)> = (0..3)
        .map(|_| {
            let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
            fake.script(FakeStep::Gated {
                output: r#"{"items":[]}"#.to_owned(),
                started: started.clone(),
                release: release.clone(),
            });
            (started, release)
        })
        .collect();

    let mut settings = WorkerSettings::new(testing::digest_keys());
    settings.resumes = Some(ResumeSettings {
        gateway,
        extractor: Arc::new(Unused),
        images: Arc::new(Unused),
        lock_timeout: Duration::from_secs(10),
    });
    let workers = Workers::start_with(pool.clone(), settings)
        .await
        .expect("start workers");
    listening(&pool, workers.jobs().len()).await;
    let queues = workers.resumes().expect("the resume workers").queues();
    let mut connection = pool.acquire().await.expect("a connection");
    queues
        .explain_fit(&mut connection, &held)
        .await
        .expect("enqueue");
    tokio::time::timeout(WAIT, calls[0].0.notified())
        .await
        .expect("the first call starts");

    let mut tx = testing::tenant_tx(&pool, org).await;
    reset_claims(&mut tx, held.application_id)
        .await
        .expect("the request by staff");
    tx.commit().await.expect("commit");
    queues
        .explain_fit(&mut connection, &held)
        .await
        .expect("enqueue");
    running(&pool, 2).await;
    // The call of another application shows that a task had the time to reach the provider.
    queues
        .explain_fit(&mut connection, &other)
        .await
        .expect("enqueue");
    drop(connection);
    tokio::time::timeout(WAIT, calls[1].0.notified())
        .await
        .expect("the call of the other application starts");

    for (_, release) in &calls {
        release.notify_one();
    }
    for _ in 0..3 {
        assert_eq!(
            common::done_of(&mut done, EXPLAIN_FIT_QUEUE).await,
            format!("{EXPLAIN_FIT_QUEUE}:succeeded")
        );
    }
    let requests = fake.requests();
    let explanations = requests.iter().filter(|r| r.purpose == "fit.explain");
    assert_eq!(explanations.count(), 2);
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    let stored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM fit_explanations WHERE application_id = $1")
            .bind(held.application_id)
            .fetch_one(&mut *tx)
            .await
            .expect("the explanations");
    assert_eq!(stored, 1);
    tx.commit().await.expect("commit");
    workers.shutdown().await.expect("workers stop");
    pool.close().await;
}
