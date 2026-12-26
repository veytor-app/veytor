//! `GET` and `PUT …/jobs/{job_id}/match-settings` and `GET …/jobs/{job_id}/ranking` (resume
//! matching spec §§6.6, 6.8, 7.5, 7.6). The scores behind a ranking are covered in `ats-core`.

mod common;
#[path = "job_match_settings/job_gate.rs"]
mod job_gate;
#[path = "job_match_settings/recovery_gaps.rs"]
mod recovery_gaps;
#[path = "job_match_settings/recovery_sets.rs"]
mod recovery_sets;
#[path = "job_match_settings/rescore_absorb.rs"]
mod rescore_absorb;
#[path = "job_match_settings/rescore_races.rs"]
mod rescore_races;
#[path = "job_match_settings/stale_save.rs"]
mod stale_save;

use std::sync::Arc;
use std::time::Duration;

use ats_api::app::{AppState, LayerConfig};
use ats_core::ai::{
    Clock, CredentialResolver, EmbedStep, EndpointSource, FakeProvider, GatewaySettings,
    InMemoryUsageStore, LlmError, LlmGateway, ProviderConfig, ProviderKind,
    StaticCredentialResolver,
};
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::calibration::configuration::{reconcile_embedding_digests, rescore_organization};
use ats_core::calibration::recovery::{reconcile_rescore_runs, recover};
use ats_core::calibration::rescore::enqueue_fanout;
use ats_core::country_packs::Purpose;
use ats_core::db::DbError;
use ats_core::fit::job::FitJobs;
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::queue::RescoreOrganizationInput;
use ats_core::queue::{EvaluateFitInput, ReevaluateFitInput, RescoreJobInput, ResumeQueue};
use ats_core::secret::Secret;
use ats_core::talent::EmbeddingConfiguration;
use ats_core::testing;
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::pipeline::insert_application;
use ats_core::testing::resumes::RecordingResumeQueue;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tokio::sync::Notify;
use uuid::Uuid;

use common::{AuthApp, TestResponse, call};

struct Org {
    app: AuthApp,
    id: OrganizationId,
    unit: BusinessUnitId,
    owner: String,
    job: String,
}

impl Org {
    async fn new(slug: &str) -> Self {
        let app = AuthApp::new().await;
        let (id, unit) = testing::create_organization(&app.pool, slug).await;
        let owner_id =
            testing::insert_user(&app.pool, id, "owner@example.com", OrgRole::Owner, None).await;
        let owner = common::session_for(&app.pool, id, owner_id).await;
        let response = call(
            &app.router,
            "POST",
            &format!("/v1/business-units/{unit}/jobs"),
            &owner,
            Some(json!({ "title": "Cook" })),
        )
        .await;
        assert_eq!(response.status, 201, "{}", response.text);
        let job = response.json()["id"].as_str().unwrap().to_owned();
        Self {
            app,
            id,
            unit,
            owner,
            job,
        }
    }

    async fn call(&self, method: &str, rest: &str, body: Option<Value>) -> TestResponse {
        let uri = format!("/v1/business-units/{}/jobs/{}/{rest}", self.unit, self.job);
        call(&self.app.router, method, &uri, &self.owner, body).await
    }

    /// A session of a member who reads the unit's jobs and changes none.
    async fn interviewer(&self) -> String {
        let user = testing::insert_user(
            &self.app.pool,
            self.id,
            "interviewer@example.com",
            OrgRole::Member,
            None,
        )
        .await;
        testing::insert_membership(
            &self.app.pool,
            self.id,
            user,
            self.unit,
            BusinessUnitRole::Interviewer,
        )
        .await;
        common::session_for(&self.app.pool, self.id, user).await
    }

    async fn saves(&self) -> usize {
        testing::snapshot(&self.app.pool, "audit_logs")
            .await
            .iter()
            .filter(|row| row.contains("job.match_settings_updated"))
            .count()
    }
}

fn settings(overall: u8, recent: u8, seniority: u8, level: Value) -> Value {
    json!({
        "weights": { "overall_skill": overall, "recent_skill": recent, "seniority": seniority },
        "recency_window_months": 24,
        "seniority_level": level,
    })
}

#[tokio::test]
async fn settings_are_read_saved_and_recorded_once() {
    let org = Org::new("ms-a").await;
    let first = org.call("GET", "match-settings", None).await;
    assert_eq!(first.status, 200, "{}", first.text);
    let first = first.json();
    assert_eq!(first["weights"]["overall_skill"], 40);
    assert_eq!(first["recency_window_months"], 36);
    assert_eq!(first["seniority_level"], Value::Null);
    assert_eq!(first["similarity"]["floor"], 0.3);
    assert_eq!(first["seniority_levels"][3]["min_years"], 5);
    assert_eq!(first["candidate_explanation_visible"], false);

    let body = settings(50, 30, 20, json!("senior"));
    for _ in 0..2 {
        let saved = org.call("PUT", "match-settings", Some(body.clone())).await;
        assert_eq!(saved.status, 200, "{}", saved.text);
        assert_eq!(saved.json()["seniority_level"], "senior");
    }
    // The second save changes nothing, so it records nothing.
    assert_eq!(org.saves().await, 1);
    let read = org.call("GET", "match-settings", None).await;
    assert_eq!(read.json()["weights"]["recent_skill"], 30);
}

#[tokio::test]
async fn settings_that_break_a_rule_are_refused() {
    let org = Org::new("ms-b").await;
    let mut without_level = settings(50, 30, 20, Value::Null);
    without_level
        .as_object_mut()
        .unwrap()
        .remove("seniority_level");
    for body in [
        without_level,
        settings(50, 30, 19, Value::Null),
        settings(0, 0, 100, Value::Null),
    ] {
        let refused = org.call("PUT", "match-settings", Some(body.clone())).await;
        assert_eq!(refused.status, 422, "{body}: {}", refused.text);
    }
    assert_eq!(org.saves().await, 0);
}

#[tokio::test]
async fn the_ranking_of_a_job_without_applications_and_its_refusals() {
    let org = Org::new("ms-c").await;
    let ranked = org.call("GET", "ranking?weights=60,40,0", None).await;
    assert_eq!(ranked.status, 200, "{}", ranked.text);
    let ranked = ranked.json();
    assert_eq!(ranked["preview"], true);
    assert_eq!(ranked["settings"]["weights"]["overall_skill"], 60);
    assert_eq!(ranked["items"], json!([]));
    assert_eq!(ranked["pending_count"], 0);
    for (query, status) in [
        ("weights=60,40", 422),
        ("weights=60,40,1", 422),
        ("weights=0,0,100", 422),
        ("limit=101", 422),
        ("cursor=nothing", 400),
    ] {
        let refused = org.call("GET", &format!("ranking?{query}"), None).await;
        assert_eq!(refused.status, status, "{query}: {}", refused.text);
    }
}

#[tokio::test]
async fn a_ranking_past_its_statement_limit_is_retryable_and_frees_its_connection() {
    let org = Org::new("ms-h").await;
    // One connection, so a later request proves the cancelled one was given back.
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(org.app.test_db.connect_options())
        .await
        .expect("connect on one connection");
    let state = AppState::new(pool, testing::digest_keys())
        .with_clock(org.app.clock.clone())
        .with_ranking_statement_timeout(Duration::from_secs(1));
    let router = ats_api::app::router(state, LayerConfig::default());
    let base = format!("/v1/business-units/{}/jobs/{}", org.unit, org.job);
    let ranking = format!("{base}/ranking");

    let mut blocker = org.app.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE applications IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let refused = call(&router, "GET", &ranking, &org.owner, None).await;
    assert_eq!(refused.status, 503, "{}", refused.text);
    assert_eq!(refused.headers["retry-after"], "5");
    let settings = format!("{base}/match-settings");
    let read = call(&router, "GET", &settings, &org.owner, None).await;
    assert_eq!(read.status, 200, "{}", read.text);

    blocker.rollback().await.unwrap();
    let ranked = call(&router, "GET", &ranking, &org.owner, None).await;
    assert_eq!(ranked.status, 200, "{}", ranked.text);
    assert!(!ranked.text.contains("candidate_explanation_visible"));
}

/// A statement cancelled while the ranking reads the embedding configuration.
struct CancelledRead;

impl CredentialResolver for CancelledRead {
    fn resolve(&self, _: Uuid) -> BoxFuture<'_, Result<Option<ProviderConfig>, LlmError>> {
        Box::pin(async { Err(LlmError::Storage(DbError::BudgetExceeded)) })
    }
}

#[tokio::test]
async fn a_cancelled_read_of_the_embedding_configuration_is_retryable() {
    let org = Org::new("ms-i").await;
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        Arc::new(CancelledRead),
        Arc::new(InMemoryUsageStore::new()),
        org.app.clock.clone() as Arc<dyn Clock>,
    );
    let router = org.app.router_with_gateway(gateway);
    let ranking = format!("/v1/business-units/{}/jobs/{}/ranking", org.unit, org.job);
    let refused = call(&router, "GET", &ranking, &org.owner, None).await;
    assert_eq!(refused.status, 503, "{}", refused.text);
    assert_eq!(refused.headers["retry-after"], "5");
}

#[tokio::test]
async fn a_job_outside_the_unit_is_not_found_before_the_permission_is_checked() {
    let org = Org::new("ms-e").await;
    let interviewer = org.interviewer().await;
    for (job, status) in [(org.job.clone(), 403), (Uuid::new_v4().to_string(), 404)] {
        let uri = format!("/v1/business-units/{}/jobs/{job}/ranking", org.unit);
        let refused = call(&org.app.router, "GET", &uri, &interviewer, None).await;
        assert_eq!(refused.status, status, "{}", refused.text);
    }
}

fn embedding_gateway(
    fake: Arc<FakeProvider>,
    app_clock: Arc<ats_core::ai::ManualClock>,
) -> LlmGateway {
    let settings = GatewaySettings {
        rate_per_minute: u32::MAX,
        monthly_token_budget: u64::MAX / 4,
        ..GatewaySettings::default()
    };
    let resolver = StaticCredentialResolver::new(ProviderConfig {
        provider: ProviderKind::Fake,
        base_url: None,
        endpoint_source: EndpointSource::Operator,
        model: "fake-model".to_owned(),
        api_key: Secret::default(),
        embedding_model: Some("fake-embed".to_owned()),
        account_generation: None,
    });
    LlmGateway::new(
        settings,
        Arc::new(resolver),
        Arc::new(InMemoryUsageStore::new()),
        app_clock,
    )
    .with_provider(fake)
}

/// A job with two scored applications, one consented candidate each, and the worker behind them.
struct Scored {
    app: AuthApp,
    unit: BusinessUnitId,
    owner: String,
    job: Uuid,
    fake: Arc<FakeProvider>,
    queue: RecordingResumeQueue,
    jobs: FitJobs,
}

impl Scored {
    async fn new() -> Self {
        Self::with_applicants(2).await
    }

    async fn with_applicants(count: usize) -> Self {
        let fake = Arc::new(FakeProvider::new());
        let clock = Arc::new(ats_core::ai::ManualClock::new(
            "2026-12-07T09:00:00Z".parse().unwrap(),
        ));
        let app = AuthApp::with_llm_gateway(embedding_gateway(fake.clone(), clock)).await;
        let (org, unit) = testing::create_organization(&app.pool, "ms-d").await;
        let user =
            testing::insert_user(&app.pool, org, "owner@example.com", OrgRole::Owner, None).await;
        let owner = common::session_for(&app.pool, org, user).await;
        let queue = RecordingResumeQueue::default();
        let jobs = FitJobs {
            pool: app.pool.clone(),
            keys: testing::digest_keys(),
            gateway: embedding_gateway(fake.clone(), app.clock.clone())
                .with_authorization_pool(app.pool.clone()),
            queue: Arc::new(queue.clone()),
            clock: app.clock.clone(),
            lock_timeout: Duration::from_secs(10),
        };
        let job = seed(&app, org, unit, user, count).await;
        for application in testing::snapshot(&app.pool, "applications").await {
            let row: Value = serde_json::from_str(&application).unwrap();
            jobs.evaluate(EvaluateFitInput {
                organization_id: org.as_uuid(),
                business_unit_id: unit.as_uuid(),
                application_id: row["id"].as_str().unwrap().parse().unwrap(),
                in_bulk: false,
            })
            .await
            .expect("the job");
        }
        Self {
            app,
            unit,
            owner,
            job,
            fake,
            queue,
            jobs,
        }
    }

    async fn call(&self, method: &str, rest: &str, body: Option<Value>) -> Value {
        let uri = format!("/v1/business-units/{}/jobs/{}/{rest}", self.unit, self.job);
        let response = call(&self.app.router, method, &uri, &self.owner, body).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    }

    /// Scored and pending applications.
    async fn counts(&self) -> (usize, u64) {
        let ranked = self.call("GET", "ranking", None).await;
        (
            ranked["items"].as_array().unwrap().len(),
            ranked["pending_count"].as_u64().unwrap(),
        )
    }

    async fn number(&self, sql: &str) -> i64 {
        scalar(&self.app.pool, sql).await
    }

    async fn tasks(&self) -> Vec<ReevaluateFitInput> {
        let tasks: String = scalar(
            &self.app.pool,
            "SELECT coalesce(jsonb_agg(input->'step_input'), '[]')::text FROM underway.task
             WHERE task_queue_name = 'fit.reevaluate_job'",
        )
        .await;
        serde_json::from_str(&tasks).expect("the task inputs")
    }

    async fn evaluate_queued(&self) {
        for evaluation in self.queue.take_evaluations() {
            self.jobs.evaluate(evaluation).await.expect("the job");
        }
    }

    /// The fan-outs on the queue, oldest first.
    async fn rescores(&self) -> Vec<RescoreJobInput> {
        let tasks: String = scalar(
            &self.app.pool,
            "SELECT coalesce(jsonb_agg(input->'step_input' ORDER BY created_at), '[]')::text
             FROM underway.task WHERE task_queue_name = 'fit.rescore_job'",
        )
        .await;
        serde_json::from_str(&tasks).expect("the task inputs")
    }

    /// Runs the newest fan-out, its children, and the evaluations they hand off.
    async fn rescore(&self) {
        let task = *self.rescores().await.last().expect("a fan-out");
        enqueue_fanout(&self.jobs, task).await.expect("the fan-out");
        for child in self.queue.take_rescored_applications() {
            self.jobs.rescore(child).await.expect("the re-score");
        }
        self.evaluate_queued().await;
    }

    async fn status(&self, status: &str) {
        execute(
            &self.app.pool,
            &format!(
                "UPDATE jobs SET status = '{status}',
                     closed_at = CASE WHEN '{status}' = 'closed' THEN now() END WHERE id = '{}'",
                self.job
            ),
        )
        .await;
    }
}

#[tokio::test]
async fn a_save_scores_the_job_again_from_the_stored_vectors() {
    let f = Scored::new().await;
    let version = "SELECT match_settings_version::bigint FROM jobs WHERE status = 'open'";
    let audits = "SELECT count(*) FROM ai_scoring_audit_logs";
    let at = |version: i64| {
        format!(
            "SELECT count(*) FROM application_fit_evaluations WHERE settings_version = {version}"
        )
    };
    let before = f.number(version).await;
    let requests = f.fake.embed_requests().len();
    assert_eq!(f.counts().await, (2, 0));
    assert_eq!(f.number(audits).await, 2);

    // A save writes no application row and no state row (ADR 0016 A11).
    let rows = "SELECT string_agg(a.xmin::text || ':' || r.xmin::text, ',' ORDER BY a.id)
        FROM applications a JOIN application_ranking_states r ON r.application_id = a.id";
    let written: String = scalar(&f.app.pool, rows).await;
    let body = settings(50, 30, 20, json!("senior"));
    f.call("PUT", "match-settings", Some(body.clone())).await;
    assert_eq!(scalar::<String>(&f.app.pool, rows).await, written);
    assert_eq!(f.number(version).await, before + 1);
    assert_eq!(f.rescores().await.len(), 1);
    assert_eq!(f.tasks().await.len(), 0);
    assert_eq!(f.counts().await, (0, 2));
    // A save that changes nothing keeps the version and asks for nothing.
    f.call("PUT", "match-settings", Some(body)).await;
    assert_eq!(f.number(version).await, before + 1);
    assert_eq!(f.rescores().await.len(), 1);

    f.rescore().await;
    assert_eq!(f.counts().await, (2, 0));
    assert_eq!(f.number(&at(before + 1)).await, 2);
    assert_eq!(f.number(audits).await, 4);
    assert_eq!(f.fake.embed_requests().len(), requests);
    let finished = "SELECT count(*) FROM job_rescore_runs
        WHERE reason = 'match_settings' AND completed_at IS NOT NULL";
    assert_eq!(f.number(finished).await, 1);

    // A current evaluation is not written again.
    for application in testing::snapshot(&f.app.pool, "application_fit_evaluations").await {
        let row: Value = serde_json::from_str(&application).unwrap();
        let task = f.rescores().await[0];
        f.jobs
            .rescore(EvaluateFitInput {
                organization_id: task.organization_id,
                business_unit_id: task.business_unit_id,
                application_id: row["application_id"].as_str().unwrap().parse().unwrap(),
                in_bulk: false,
            })
            .await
            .expect("the re-score");
    }
    assert_eq!(f.number(audits).await, 4);

    // Stored vectors score a closed job too.
    f.status("closed").await;
    f.call(
        "PUT",
        "match-settings",
        Some(settings(60, 40, 0, Value::Null)),
    )
    .await;
    f.rescore().await;
    assert_eq!(f.number(&at(before + 2)).await, 2);
    assert_eq!(f.number(audits).await, 6);
    assert_eq!(f.fake.embed_requests().len(), requests);
}

/// A save pays for no application that was never scored.
#[tokio::test]
async fn a_save_scores_again_only_the_applications_that_have_an_evaluation() {
    let f = Scored::new().await;
    for table in ["application_fit_evaluations", "candidate_skill_embeddings"] {
        execute(
            &f.app.pool,
            &format!(
                "DELETE FROM {table} WHERE candidate_id =
                     (SELECT id FROM candidates WHERE email = 'bia@example.com')"
            ),
        )
        .await;
    }
    let scored: Uuid = scalar(
        &f.app.pool,
        "SELECT application_id FROM application_fit_evaluations",
    )
    .await;
    let requests = f.fake.embed_requests().len();
    let asked = "SELECT count(*) FROM underway.task WHERE task_queue_name IN
        ('fit.evaluate_application', 'fit.rescore_application', 'fit.reevaluate_job')";

    f.call(
        "PUT",
        "match-settings",
        Some(settings(50, 30, 20, json!("senior"))),
    )
    .await;
    let fanout = *f.rescores().await.last().expect("a fan-out");
    enqueue_fanout(&f.jobs, fanout).await.expect("the fan-out");
    let children = f.queue.take_rescored_applications();
    assert_eq!(
        children
            .iter()
            .map(|c| c.application_id)
            .collect::<Vec<_>>(),
        [scored]
    );
    for child in children {
        f.jobs.rescore(child).await.expect("the re-score");
    }

    assert!(f.queue.take_evaluations().is_empty());
    assert_eq!(f.number(asked).await, 0);
    assert_eq!(f.fake.embed_requests().len(), requests);
    assert_eq!(f.counts().await, (1, 1));
}

#[tokio::test]
async fn a_save_hands_superseded_evidence_and_missing_vectors_to_a_full_evaluation() {
    let f = Scored::new().await;
    let current =
        "SELECT count(*) FROM application_fit_evaluations e JOIN jobs j ON j.id = e.job_id
        WHERE e.settings_version = j.match_settings_version";
    let requests = f.fake.embed_requests().len();

    // One skill vector is gone: that application is evaluated again, with one request.
    execute(
        &f.app.pool,
        "DELETE FROM candidate_skill_embeddings WHERE candidate_id =
             (SELECT candidate_id FROM candidate_skill_embeddings ORDER BY candidate_id LIMIT 1)",
    )
    .await;
    f.call(
        "PUT",
        "match-settings",
        Some(settings(50, 50, 0, Value::Null)),
    )
    .await;
    f.rescore().await;
    assert_eq!(f.number(current).await, 2);
    assert_eq!(f.fake.embed_requests().len(), requests + 1);

    // A criterion changed since the score: no similarity of those rows is used again.
    execute(
        &f.app.pool,
        "UPDATE jobs SET requirements_json =
             jsonb_set(requirements_json, '{criteria,0,name}', '\"Python\"')",
    )
    .await;
    f.call(
        "PUT",
        "match-settings",
        Some(settings(70, 30, 0, Value::Null)),
    )
    .await;
    f.rescore().await;
    assert_eq!(f.number(current).await, 2);
    assert!(f.fake.embed_requests().len() > requests + 1);
    assert_eq!(f.counts().await, (2, 0));
}

/// Adds `count` evaluated applications to the job, each a copy of an evaluated one.
async fn copy_evaluated(pool: &PgPool, count: u32) {
    let mut inserts = Vec::new();
    for (name, table, source, changes) in [
        (
            "c",
            "candidates",
            "candidates t ON t.id = (s.e).candidate_id",
            "'id', n.candidate, 'email', n.i || '@copy.example', 'phone', NULL",
        ),
        (
            "a",
            "applications",
            "applications t ON t.id = (s.e).application_id",
            "'id', n.application, 'candidate_id', n.candidate, 'resume_document_id', NULL",
        ),
        (
            "d",
            "candidate_documents",
            "resume_parses p ON p.id = (s.e).resume_parse_id
             JOIN candidate_documents t ON t.id = p.document_id",
            "'id', n.document, 'candidate_id', n.candidate, 'application_id', n.application,
             'object_key', n.document::text",
        ),
        (
            "p",
            "resume_parses",
            "resume_parses t ON t.id = (s.e).resume_parse_id",
            "'id', n.parse, 'candidate_id', n.candidate, 'document_id', n.document",
        ),
    ] {
        // A generated column takes no value.
        let columns: String = scalar(
            pool,
            &format!(
                "SELECT string_agg(column_name, ', ' ORDER BY ordinal_position)
                 FROM information_schema.columns
                 WHERE table_name = '{table}' AND is_generated = 'NEVER'"
            ),
        )
        .await;
        let selected: Vec<String> = columns.split(", ").map(|c| format!("r.{c}")).collect();
        inserts.push(format!(
            "{name} AS (
                 INSERT INTO {table} ({columns})
                 SELECT {} FROM n CROSS JOIN source s JOIN {source}
                 CROSS JOIN LATERAL jsonb_populate_record(t, jsonb_build_object({changes})) r
             )",
            selected.join(", ")
        ));
    }
    let _: i64 = scalar(
        pool,
        &format!(
            "WITH source AS (
                 SELECT e FROM application_fit_evaluations e LIMIT 1
             ), n AS (
                 SELECT i, gen_random_uuid() AS candidate, gen_random_uuid() AS document,
                     gen_random_uuid() AS parse, gen_random_uuid() AS application
                 FROM generate_series(1, {count}) i
             ), {}, e AS (
                 INSERT INTO application_fit_evaluations
                 SELECT (jsonb_populate_record(s.e, jsonb_build_object(
                     'id', gen_random_uuid(), 'candidate_id', n.candidate,
                     'application_id', n.application, 'resume_parse_id', n.parse))).*
                 FROM n, source s RETURNING 1
             )
             SELECT count(*) FROM e",
            inserts.join(", ")
        ),
    )
    .await;
}

#[tokio::test]
async fn a_fan_out_goes_on_after_its_last_batch_and_stops_for_a_newer_save() {
    let f = Scored::new().await;
    copy_evaluated(&f.app.pool, 1198).await;
    f.call(
        "PUT",
        "match-settings",
        Some(settings(50, 50, 0, Value::Null)),
    )
    .await;
    let task = f.rescores().await[0];

    // Killed in its third batch, then replayed.
    f.queue.allow_rescores(Some(1000));
    assert!(enqueue_fanout(&f.jobs, task).await.is_err());
    assert_eq!(f.queue.take_rescored_applications().len(), 1000);
    f.queue.allow_rescores(None);
    enqueue_fanout(&f.jobs, task).await.expect("the replay");
    assert_eq!(f.queue.take_rescored_applications().len(), 200);
    enqueue_fanout(&f.jobs, task)
        .await
        .expect("a second replay");
    assert!(f.queue.take_rescored_applications().is_empty());

    // A newer save ends the older run where it stands.
    f.call(
        "PUT",
        "match-settings",
        Some(settings(60, 40, 0, Value::Null)),
    )
    .await;
    let older = f.rescores().await[1];
    f.queue.allow_rescores(Some(500));
    assert!(enqueue_fanout(&f.jobs, older).await.is_err());
    f.queue.take_rescored_applications();
    f.queue.allow_rescores(None);
    f.call(
        "PUT",
        "match-settings",
        Some(settings(70, 30, 0, Value::Null)),
    )
    .await;
    enqueue_fanout(&f.jobs, older).await.expect("the old task");
    assert!(f.queue.take_rescored_applications().is_empty());
    let untouched = "SELECT count(*) FROM job_rescore_runs WHERE cursor IS NULL";
    assert_eq!(f.number(untouched).await, 1);
}

/// A batch holds the job gate, so its children go in with one statement, and a child whose key
/// is live is skipped without stopping the others.
#[tokio::test]
async fn a_batch_of_children_is_one_insert_that_skips_the_live_keys() {
    let mut f = Scored::new().await;
    copy_evaluated(&f.app.pool, 498).await;
    f.jobs.queue = Arc::new(
        ats_workers::resume_jobs::ResumeQueues::build(f.app.pool.clone())
            .await
            .expect("the queues"),
    );
    f.call(
        "PUT",
        "match-settings",
        Some(settings(50, 50, 0, Value::Null)),
    )
    .await;
    let task = f.rescores().await[0];
    execute(
        &f.app.pool,
        &format!(
            "INSERT INTO underway.task (id, task_queue_name, input, timeout, heartbeat, ttl,
                 delay, retry_policy, concurrency_key, priority)
             SELECT gen_random_uuid(), 'fit.rescore_application', input, timeout, heartbeat,
                    ttl, delay, retry_policy, (SELECT min(id::text) FROM applications)
                    || ':{}:0', priority
             FROM underway.task WHERE task_queue_name = 'fit.rescore_job'",
            task.match_settings_version
        ),
    )
    .await;
    sqlx::raw_sql(
        "CREATE TABLE task_inserts (rows bigint NOT NULL);
         CREATE FUNCTION count_task_insert() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN INSERT INTO task_inserts SELECT count(*) FROM added; RETURN NULL; END $$;
         CREATE TRIGGER count_task_insert AFTER INSERT ON underway.task
         REFERENCING NEW TABLE AS added
         FOR EACH STATEMENT EXECUTE FUNCTION count_task_insert();",
    )
    .execute(&f.app.pool)
    .await
    .unwrap();

    enqueue_fanout(&f.jobs, task).await.expect("the fan-out");

    assert_eq!(f.number("SELECT count(*) FROM task_inserts").await, 1);
    assert_eq!(
        f.number("SELECT sum(rows)::bigint FROM task_inserts").await,
        499
    );
    let children = "SELECT count(DISTINCT concurrency_key) FROM underway.task
        WHERE task_queue_name = 'fit.rescore_application'";
    assert_eq!(f.number(children).await, 500);
    let runs = "SELECT count(DISTINCT input->>'job_id') FROM underway.task
        WHERE task_queue_name = 'fit.rescore_application'
          AND concurrency_key <> (SELECT min(id::text) FROM applications) || ':' ||
              (SELECT match_settings_version FROM jobs LIMIT 1) || ':0'";
    assert_eq!(f.number(runs).await, 499);
}

/// A saved job whose fan-out ran and whose children were all lost.
async fn lost_children() -> Scored {
    let f = Scored::new().await;
    f.call(
        "PUT",
        "match-settings",
        Some(settings(50, 50, 0, Value::Null)),
    )
    .await;
    let task = f.rescores().await[0];
    enqueue_fanout(&f.jobs, task).await.expect("the fan-out");
    f.queue.take_rescored_applications();
    f
}

impl Scored {
    /// The passes the sweep asks for, 15 minutes later.
    async fn due(&self) -> Vec<RescoreJobInput> {
        self.app.clock.advance(Duration::from_secs(15 * 60));
        reconcile_rescore_runs(&self.app.pool, &self.queue, self.app.clock.as_ref())
            .await
            .expect("the sweep");
        self.queue.take_recoveries()
    }

    async fn run_row(&self) -> Value {
        let row: String = scalar(
            &self.app.pool,
            "SELECT to_jsonb(r)::text FROM job_rescore_runs r",
        )
        .await;
        serde_json::from_str(&row).expect("the run")
    }
}

#[tokio::test]
async fn a_recovery_enqueues_the_same_evidence_three_times_then_gives_up() {
    let f = lost_children().await;
    reconcile_rescore_runs(&f.app.pool, &f.queue, f.app.clock.as_ref())
        .await
        .expect("the sweep");
    assert!(f.queue.take_recoveries().is_empty(), "due 15 minutes later");

    for pass in 1..=3 {
        let due = f.due().await;
        assert_eq!(due.len(), 1, "pass {pass}");
        recover(&f.jobs, due[0]).await.expect("the pass");
        let asked = f.queue.take_evaluations();
        assert_eq!(asked.len(), 2, "pass {pass}");
        // A board learns of no score of a pass over a whole job.
        assert!(asked.iter().all(|one| one.in_bulk), "pass {pass}");
        assert_eq!(f.run_row().await["outstanding_count"], 2);
    }
    // No task of the third attempt is live, so that pass gave the run up.
    assert_eq!(f.run_row().await["incomplete_reason"], "attempts_exhausted");
    assert!(f.due().await.is_empty());
}

#[tokio::test]
async fn a_recovery_settles_the_run_once_every_application_is_scored() {
    let f = lost_children().await;
    let due = f.due().await;
    recover(&f.jobs, due[0]).await.expect("the pass");
    f.evaluate_queued().await;
    assert_eq!(f.counts().await, (2, 0));

    let due = f.due().await;
    recover(&f.jobs, due[0]).await.expect("the pass");
    assert!(f.queue.take_evaluations().is_empty());
    let run = f.run_row().await;
    assert_eq!(run["outstanding_count"], 0);
    assert_eq!(run["incomplete_at"], Value::Null);
    assert!(f.due().await.is_empty());
}

#[tokio::test]
async fn three_passes_that_fail_to_settle_end_the_run() {
    let f = lost_children().await;
    f.queue.allow_rescores(Some(0));
    for failed in 1..=3 {
        let due = f.due().await;
        assert!(recover(&f.jobs, due[0]).await.is_err());
        assert_eq!(f.run_row().await["unsettled_recovery_passes"], failed);
    }
    let fourth = f.due().await;
    recover(&f.jobs, fourth[0]).await.expect("the pass");
    assert_eq!(f.run_row().await["incomplete_reason"], "settlement_failed");
    assert!(f.due().await.is_empty());
}

#[tokio::test]
async fn one_live_task_of_a_run_absorbs_the_next_one() {
    let f = lost_children().await;
    let queues = ats_workers::resume_jobs::ResumeQueues::build(f.app.pool.clone())
        .await
        .expect("the queues");
    let task = f.rescores().await[0];
    let mut connection = f.app.pool.acquire().await.unwrap();
    for _ in 0..2 {
        ResumeQueue::recover_rescore_run(&queues, &mut connection, &task, "run")
            .await
            .expect("the enqueue");
    }
    let queued = "SELECT count(*) FROM underway.task
        WHERE task_queue_name = 'fit.recover_rescore_run'";
    assert_eq!(f.number(queued).await, 1);
}

#[tokio::test]
async fn new_evidence_and_the_job_status_reopen_a_settled_run() {
    let f = lost_children().await;
    let due = f.due().await;
    recover(&f.jobs, due[0]).await.expect("the pass");
    f.evaluate_queued().await;
    let due = f.due().await;
    recover(&f.jobs, due[0]).await.expect("the pass");
    let settled = f.run_row().await;
    assert_eq!(settled["outstanding_count"], 0);

    // A purge reopens nothing. New evidence of a candidate without a score does.
    execute(
        &f.app.pool,
        "DELETE FROM application_fit_evaluations WHERE application_id =
             (SELECT application_id FROM application_fit_evaluations LIMIT 1)",
    )
    .await;
    assert_eq!(f.run_row().await, settled);
    execute(
        &f.app.pool,
        "UPDATE candidates SET email = 'new-' || email WHERE id NOT IN
             (SELECT candidate_id FROM application_fit_evaluations)",
    )
    .await;
    let reopened = f.run_row().await;
    assert_eq!(reopened["outstanding_count"], Value::Null);
    assert!(reopened["evidence_revision"].as_i64() > settled["evidence_revision"].as_i64());

    // A closed job schedules no pass, and opening it brings the run back.
    f.status("closed").await;
    assert!(f.due().await.is_empty());
    f.status("open").await;
    let due = f.due().await;
    recover(&f.jobs, due[0]).await.expect("the pass");
    assert_eq!(f.queue.take_evaluations().len(), 1);
}

/// A transition locks the job and then its run. A contact edit, which reopens the run, takes them
/// in the same order, so neither is the victim of a deadlock.
#[tokio::test]
async fn a_contact_edit_and_a_job_transition_do_not_deadlock() {
    let f = lost_children().await;
    let candidate: Uuid = scalar(
        &f.app.pool,
        "SELECT candidate_id FROM applications ORDER BY id LIMIT 1",
    )
    .await;
    let organization: Uuid = scalar(&f.app.pool, "SELECT organization_id FROM jobs").await;
    let organization = OrganizationId::from_uuid(organization);
    let mut transition = testing::tenant_tx(&f.app.pool, organization).await;
    // As a transition does: the job first.
    testing::execute_plain(&mut transition, "SELECT id FROM jobs FOR UPDATE").await;
    let holder = testing::backend_pid(&mut transition).await;

    let router = f.app.router.clone();
    let owner = f.owner.clone();
    let uri = format!("/v1/business-units/{}/candidates/{candidate}", f.unit);
    let mut edit = tokio::spawn(async move {
        let body = json!({ "phone": "+14155550143" });
        call(&router, "PATCH", &uri, &owner, Some(body)).await
    });
    // The edit holds what it took before it waits for the job.
    while !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
    )
    .bind(holder)
    .fetch_one(&f.app.pool)
    .await
    .unwrap()
    {
        if edit.is_finished() {
            let done = (&mut edit).await.unwrap();
            panic!("the edit never waited: {} {}", done.status, done.text);
        }
        tokio::task::yield_now().await;
    }
    // Panics on a deadlock. The edit must hold no run lock here.
    testing::execute_plain(
        &mut transition,
        "UPDATE jobs SET status = 'closed', closed_at = now()",
    )
    .await;
    transition.commit().await.unwrap();

    let edited = edit.await.unwrap();
    assert_eq!(edited.status, 200, "{}", edited.text);
}

#[tokio::test]
async fn a_pass_whose_evidence_changed_neither_settles_nor_charges_a_failure() {
    let f = lost_children().await;
    let due = f.due().await;
    execute(
        &f.app.pool,
        "UPDATE job_rescore_runs SET pending_recovery_revision = evidence_revision",
    )
    .await;
    f.status("closed").await;
    f.status("open").await;
    recover(&f.jobs, due[0]).await.expect("the pass");
    assert_eq!(f.run_row().await["unsettled_recovery_passes"], 0);
}

#[tokio::test]
async fn another_embedding_configuration_evaluates_the_scores_of_the_organization_again() {
    let f = Scored::new().await;
    let organization: Uuid = scalar(&f.app.pool, "SELECT organization_id FROM jobs").await;
    let scan = |target| RescoreOrganizationInput {
        organization_id: organization,
        target,
    };
    // Under the configuration that scored them, neither scan asks.
    let current = Some(current_digest());
    for target in [None, current.clone()] {
        rescore_organization(&f.jobs, scan(target))
            .await
            .expect("the scan");
    }
    assert!(f.queue.take_evaluations().is_empty());

    execute(
        &f.app.pool,
        "UPDATE application_fit_evaluations SET config_digest = repeat('0', 64)",
    )
    .await;
    reconcile_embedding_digests(&f.app.pool, &f.queue)
        .await
        .expect("the sweep");
    assert_eq!(f.queue.take_organization_scans(), [scan(None)]);
    rescore_organization(&f.jobs, scan(None))
        .await
        .expect("the scan");
    assert_eq!(f.queue.take_evaluations().len(), 2);
}

#[tokio::test]
async fn an_evaluation_commit_a_settings_save_and_a_move_finish_together() {
    let f = Scored::new().await;
    let application: Uuid = scalar(
        &f.app.pool,
        "SELECT application_id FROM application_fit_evaluations LIMIT 1",
    )
    .await;

    // A save finishes while another transaction holds every application row.
    let mut held = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM applications FOR UPDATE")
        .execute(&mut *held)
        .await
        .unwrap();
    f.call(
        "PUT",
        "match-settings",
        Some(settings(50, 50, 0, Value::Null)),
    )
    .await;
    held.rollback().await.unwrap();

    // An evaluation with a candidate call is paused right before its commit.
    forget_the_scores(&f).await;
    let task = f.rescores().await[0];
    let evaluation = EvaluateFitInput {
        organization_id: task.organization_id,
        business_unit_id: task.business_unit_id,
        application_id: application,
        in_bulk: false,
    };
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    f.fake.script_embed(EmbedStep::Gated {
        started: started.clone(),
        release: release.clone(),
    });
    let stages = f.call("GET", "stages", None).await;
    let uri = format!(
        "/v1/business-units/{}/applications/{application}/move-stage",
        f.unit
    );
    let body = json!({
        "from_stage_id": stages["items"][0]["id"],
        "to_stage_id": stages["items"][1]["id"],
        "expected_revision": 0,
    });
    let others = async {
        started.notified().await;
        release.notify_one();
        tokio::join!(
            f.call(
                "PUT",
                "match-settings",
                Some(settings(60, 40, 0, Value::Null))
            ),
            call(&f.app.router, "POST", &uri, &f.owner, Some(body)),
        )
    };
    let (evaluated, (_, moved)) = tokio::join!(f.jobs.evaluate(evaluation), others);
    evaluated.expect("no deadlock in the evaluation");
    assert_eq!(moved.status, 200, "{}", moved.text);
}

/// The `digest(0)` of the configuration the worker embeds with.
fn current_digest() -> String {
    EmbeddingConfiguration::of(&rescore_races::provider("fake-embed"))
        .expect("a configuration")
        .digest(0)
}

/// What the hourly scan asks for.
async fn swept(f: &Scored) -> Vec<EvaluateFitInput> {
    let organization_id = scalar(&f.app.pool, "SELECT organization_id FROM jobs").await;
    let scan = RescoreOrganizationInput {
        organization_id,
        target: None,
    };
    rescore_organization(&f.jobs, scan).await.expect("the scan");
    f.queue.take_evaluations()
}

async fn forget_the_scores(f: &Scored) {
    for table in ["application_fit_evaluations", "candidate_skill_embeddings"] {
        execute(&f.app.pool, &format!("DELETE FROM {table}")).await;
    }
}

fn away() -> LlmError {
    LlmError::ProviderRejected { status: 400 }
}

#[tokio::test]
async fn the_sweep_asks_again_for_a_score_that_gave_up_before_anything_was_sent() {
    let f = Scored::new().await;
    forget_the_scores(&f).await;
    execute(&f.app.pool, "DELETE FROM job_criterion_embeddings").await;
    reconcile_embedding_digests(&f.app.pool, &f.queue)
        .await
        .expect("the sweep");
    assert_eq!(f.queue.take_organization_scans().len(), 1);

    // The embedding of the criteria fails, so nothing of a candidate is sent or recorded.
    let asked = swept(&f).await;
    assert_eq!(asked.len(), 2);
    f.fake.script_embed_failure(away());
    assert!(f.jobs.evaluate(asked[0]).await.is_err());

    // While a task is unfinished, its application is left to it.
    let queues = ats_workers::resume_jobs::ResumeQueues::build(f.app.pool.clone())
        .await
        .expect("the queues");
    let mut connection = f.app.pool.acquire().await.unwrap();
    ResumeQueue::evaluate_fit(&queues, &mut connection, &asked[0])
        .await
        .expect("the enqueue");
    assert_eq!(swept(&f).await, [asked[1]]);
    execute(&f.app.pool, "DELETE FROM underway.task").await;

    for evaluation in swept(&f).await {
        f.jobs.evaluate(evaluation).await.expect("the job");
    }
    assert_eq!(f.counts().await, (2, 0));
    assert!(swept(&f).await.is_empty());
}

#[tokio::test]
async fn the_sweep_leaves_alone_what_it_must_not_ask_for() {
    let f = Scored::new().await;
    forget_the_scores(&f).await;
    assert_eq!(swept(&f).await.len(), 2);

    f.status("closed").await;
    assert!(swept(&f).await.is_empty());
    f.status("open").await;

    // A call that was sent and failed was paid.
    let asked = swept(&f).await;
    f.fake.script_embed_failure(away());
    f.jobs.evaluate(asked[0]).await.expect("the recorded end");
    assert_eq!(swept(&f).await, [asked[1]]);

    execute(&f.app.pool, "DELETE FROM resume_parses").await;
    assert!(swept(&f).await.is_empty());
}

#[tokio::test]
async fn candidate_visibility_is_stored_kept_when_left_out_and_recorded() {
    let org = Org::new("ms-f").await;
    let mut body = settings(50, 30, 20, json!("senior"));
    org.call("PUT", "match-settings", Some(body.clone())).await;

    body["candidate_explanation_visible"] = json!(true);
    for _ in 0..2 {
        let saved = org.call("PUT", "match-settings", Some(body.clone())).await;
        assert_eq!(saved.status, 200, "{}", saved.text);
        assert_eq!(saved.json()["candidate_explanation_visible"], true);
    }
    // Only the first of the two changed something.
    assert_eq!(org.saves().await, 2);

    // A client that does not know the setting, or sends null, never turns it off.
    for left_out in [None, Some(Value::Null)] {
        let mut kept = settings(60, 40, 0, Value::Null);
        if let Some(null) = left_out {
            kept["candidate_explanation_visible"] = null;
        }
        let saved = org.call("PUT", "match-settings", Some(kept)).await;
        assert_eq!(saved.status, 200, "{}", saved.text);
        assert_eq!(saved.json()["candidate_explanation_visible"], true);
    }
    let read = org.call("GET", "match-settings", None).await.json();
    assert_eq!(read["candidate_explanation_visible"], true);

    let audit = testing::snapshot(&org.app.pool, "audit_logs")
        .await
        .iter()
        .map(|row| serde_json::from_str::<Value>(row).unwrap())
        .filter(|row| row["action"] == "job.match_settings_updated")
        .map(|row| {
            let details = &row["details"];
            (
                details["old"]["candidate_explanation_visible"].clone(),
                details["new"]["candidate_explanation_visible"].clone(),
            )
        })
        .collect::<Vec<_>>();
    assert!(audit.contains(&(json!(false), json!(true))), "{audit:?}");
}

#[tokio::test]
async fn the_settings_of_another_units_job_are_neither_read_nor_changed() {
    let org = Org::new("ms-g").await;
    let other = testing::create_business_unit(&org.app.pool, org.id, "Other").await;
    let uri = format!("/v1/business-units/{other}/jobs/{}/match-settings", org.job);
    let mut body = settings(50, 30, 20, Value::Null);
    body["candidate_explanation_visible"] = json!(true);
    for (method, body) in [("GET", None), ("PUT", Some(body))] {
        let refused = call(&org.app.router, method, &uri, &org.owner, body).await;
        assert_eq!(refused.status, 404, "{method}: {}", refused.text);
    }
    let read = org.call("GET", "match-settings", None).await.json();
    assert_eq!(read["candidate_explanation_visible"], false);
    assert_eq!(org.saves().await, 0);
}

#[tokio::test]
async fn a_change_of_candidate_visibility_alone_scores_nothing_again() {
    let f = Scored::new().await;
    let version = "SELECT match_settings_version::bigint FROM jobs WHERE status = 'open'";
    let before = f.number(version).await;
    let evaluations = testing::snapshot(&f.app.pool, "application_fit_evaluations").await;
    let ai_audits = testing::snapshot(&f.app.pool, "ai_scoring_audit_logs").await;

    let mut body = f.call("GET", "match-settings", None).await;
    let body = body.as_object_mut().expect("the settings");
    body.remove("similarity");
    body.remove("seniority_levels");
    body.remove("version");
    for visible in [true, false] {
        body.insert("candidate_explanation_visible".to_owned(), json!(visible));
        let saved = f
            .call("PUT", "match-settings", Some(Value::Object(body.clone())))
            .await;
        assert_eq!(saved["candidate_explanation_visible"], visible);
    }

    assert_eq!(f.number(version).await, before);
    assert_eq!(f.tasks().await.len(), 0);
    assert_eq!(f.counts().await, (2, 0));
    assert_eq!(
        testing::snapshot(&f.app.pool, "application_fit_evaluations").await,
        evaluations
    );
    assert_eq!(
        testing::snapshot(&f.app.pool, "ai_scoring_audit_logs").await,
        ai_audits
    );
    let saves = "SELECT count(*) FROM audit_logs WHERE action = 'job.match_settings_updated'";
    assert_eq!(f.number(saves).await, 2);
}

/// An open job with `count` applications, each with a consented, parsed resume.
async fn seed(
    app: &AuthApp,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
    count: usize,
) -> Uuid {
    let now = "2026-12-07T09:00:00Z".parse().unwrap();
    let (mut first, mut job) = (None, None);
    for index in 0..count {
        let email = match index {
            0 => "ana@example.com".to_owned(),
            1 => "bia@example.com".to_owned(),
            _ => format!("cai{index}@example.com"),
        };
        let candidate =
            testing::insert_candidate(&app.pool, org, unit, user, "Ana", &email, now).await;
        let application = match first {
            None => {
                let inserted = insert_application(&app.pool, org, unit, candidate, user, now).await;
                first = Some(inserted.application_id);
                job = Some(inserted.job_id);
                inserted.application_id
            }
            // The later applications join the first one's job.
            Some(first) => {
                let id = Uuid::new_v4();
                execute(
                    &app.pool,
                    &format!(
                        "INSERT INTO applications
                         SELECT (jsonb_populate_record(a, jsonb_build_object(
                             'id', '{id}', 'candidate_id', '{}'))).*
                         FROM applications a WHERE a.id = '{first}'",
                        candidate.as_uuid()
                    ),
                )
                .await;
                id
            }
        };
        let grant = append_consent(
            &app.pool,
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
        let document = Uuid::new_v4();
        let (org, unit, candidate) = (org.as_uuid(), unit.as_uuid(), candidate.as_uuid());
        execute(
            &app.pool,
            &format!(
                "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                     candidate_id, application_id, kind, object_key, content_kind, size_bytes,
                     sha256, created_at, channel, review_status)
                 VALUES ('{document}', '{org}', '{unit}', '{candidate}', '{application}', 'resume',
                     'org/{org}/resumes/{document}', 'pdf', 10,
                     encode(sha256(convert_to('{document}', 'UTF8')), 'hex'), now(),
                     'staff_upload', 'accepted')"
            ),
        )
        .await;
        let profile = r#"{"version":1,"positions":[],"languages":[],
            "skills":[{"name":"Rust","windows":[{"start":"2020-01"}]}]}"#;
        execute(
            &app.pool,
            &format!(
                "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                     document_id, status, extractor, parser_version, source_text,
                     source_text_sha256, parsed_profile_json, consent_grant_id, received_on,
                     created_at, completed_at)
                 VALUES (gen_random_uuid(), '{org}', '{unit}', '{candidate}', '{document}',
                     'succeeded', 'pdf_text', 'rp1', 'text', sha256(convert_to('text', 'UTF8')),
                     '{profile}'::jsonb, '{grant}', '2026-12-01', now(), now())"
            ),
        )
        .await;
    }
    let job = job.expect("a job");
    let criteria = json!([{ "id": Uuid::from_u128(1), "name": "Rust", "weight": 100 }]);
    execute(
        &app.pool,
        &format!(
            "UPDATE jobs SET status = 'open', opened_at = now(), requirements_json =
                 jsonb_set(requirements_json, '{{criteria}}', '{criteria}'::jsonb)
             WHERE id = '{job}'"
        ),
    )
    .await;
    job
}

/// Reads across the row-level security of every organization.
async fn scalar<T>(pool: &PgPool, sql: &str) -> T
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
{
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let value = sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    value
}

async fn execute(pool: &PgPool, sql: &str) {
    let _: i64 = scalar(
        pool,
        &format!("WITH c AS ({sql} RETURNING 1) SELECT count(*) FROM c"),
    )
    .await;
}
