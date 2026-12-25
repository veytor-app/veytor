//! `GET` and `PUT …/jobs/{job_id}/match-settings` and `GET …/jobs/{job_id}/ranking` (resume
//! matching spec §§6.6, 6.8, 7.5, 7.6). The scores behind a ranking are covered in `ats-core`.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_api::app::{AppState, LayerConfig};
use ats_core::ai::{
    EndpointSource, FakeProvider, GatewaySettings, InMemoryUsageStore, LlmGateway, ProviderConfig,
    ProviderKind, StaticCredentialResolver,
};
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::country_packs::Purpose;
use ats_core::fit::job::FitJobs;
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::queue::{EvaluateFitInput, ReevaluateFitInput};
use ats_core::secret::Secret;
use ats_core::testing;
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::pipeline::insert_application;
use ats_core::testing::resumes::RecordingResumeQueue;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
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
}

#[tokio::test]
async fn a_job_outside_the_unit_is_not_found_before_the_permission_is_checked() {
    let org = Org::new("ms-e").await;
    let user = testing::insert_user(
        &org.app.pool,
        org.id,
        "interviewer@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &org.app.pool,
        org.id,
        user,
        org.unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    let interviewer = common::session_for(&org.app.pool, org.id, user).await;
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
        let job = seed(&app, org, unit, user).await;
        for application in testing::snapshot(&app.pool, "applications").await {
            let row: Value = serde_json::from_str(&application).unwrap();
            jobs.evaluate(EvaluateFitInput {
                organization_id: org.as_uuid(),
                business_unit_id: unit.as_uuid(),
                application_id: row["id"].as_str().unwrap().parse().unwrap(),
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

    async fn work(&self, task: ReevaluateFitInput) {
        self.jobs.reevaluate(task).await.expect("the re-evaluation");
        for evaluation in self.queue.take_evaluations() {
            self.jobs.evaluate(evaluation).await.expect("the job");
        }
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
    let tasks = f.tasks().await;
    assert_eq!(tasks.len(), 1);
    assert_eq!(f.counts().await, (0, 2));
    // A save that changes nothing keeps the version and asks for nothing.
    f.call("PUT", "match-settings", Some(body)).await;
    assert_eq!(f.number(version).await, before + 1);
    assert_eq!(f.tasks().await.len(), 1);

    f.work(tasks[0]).await;
    assert_eq!(f.counts().await, (2, 0));
    assert_eq!(f.number(&at(before + 1)).await, 2);
    assert_eq!(f.number(audits).await, 4);
    assert_eq!(f.fake.embed_requests().len(), requests);

    // A closed job waits for its next opening.
    f.status("closed").await;
    f.call(
        "PUT",
        "match-settings",
        Some(settings(60, 40, 0, Value::Null)),
    )
    .await;
    f.work(tasks[0]).await;
    assert_eq!(f.number(&at(before + 2)).await, 0);
    f.status("open").await;
    f.work(tasks[0]).await;
    assert_eq!(f.number(&at(before + 2)).await, 2);
    assert_eq!(f.number(audits).await, 6);
    assert_eq!(f.fake.embed_requests().len(), requests);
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
    let explanations = testing::snapshot(&f.app.pool, "fit_explanations").await;
    let ai_audits = testing::snapshot(&f.app.pool, "ai_scoring_audit_logs").await;

    let mut body = f.call("GET", "match-settings", None).await;
    let body = body.as_object_mut().expect("the settings");
    body.remove("similarity");
    body.remove("seniority_levels");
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
        testing::snapshot(&f.app.pool, "fit_explanations").await,
        explanations
    );
    assert_eq!(
        testing::snapshot(&f.app.pool, "ai_scoring_audit_logs").await,
        ai_audits
    );
    let saves = "SELECT count(*) FROM audit_logs WHERE action = 'job.match_settings_updated'";
    assert_eq!(f.number(saves).await, 2);
}

/// An open job with two criteria and two applications, each with a consented, parsed resume.
async fn seed(app: &AuthApp, org: OrganizationId, unit: BusinessUnitId, user: UserId) -> Uuid {
    let now = "2026-12-07T09:00:00Z".parse().unwrap();
    let (mut first, mut job) = (None, None);
    for email in ["ana@example.com", "bia@example.com"] {
        let candidate =
            testing::insert_candidate(&app.pool, org, unit, user, "Ana", email, now).await;
        let application = match first {
            None => {
                let inserted = insert_application(&app.pool, org, unit, candidate, user, now).await;
                first = Some(inserted.application_id);
                job = Some(inserted.job_id);
                inserted.application_id
            }
            // The second application joins the first one's job.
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
