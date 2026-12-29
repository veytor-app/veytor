//! `GET …/applications/{application_id}/fit` and `POST …/fit/evaluate` (resume matching spec
//! §§7.6, 6.7) on a real PostgreSQL 17, with the fake provider. Scores are computed by the job
//! itself; interleavings are held by row locks, never by time.

mod common;

use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

use ats_api::app::{AppState, LayerConfig};
use ats_core::ai::{
    Clock, EmbedStep, EndpointSource, FakeProvider, FakeStep, GatewaySettings, InMemoryUsageStore,
    LlmGateway, ProviderConfig, ProviderKind, StaticCredentialResolver,
};
use ats_core::candidates::identity::ProofKind;
use ats_core::country_packs::Purpose;
use ats_core::extensions::Extensions;
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::fit::job::FitJobs;
use ats_core::ids::{BusinessUnitId, CandidateId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::erasure::Erasure;
use ats_core::privacy::sweep::sweep_organization;
use ats_core::queue::{EVALUATE_FIT_QUEUE, EvaluateFitInput, ExplainFitInput, ResumeQueue};
use ats_core::secret::Secret;
use ats_core::testing::resumes::RecordingResumeQueue;
use ats_core::testing::{self, ai_feature::append_consent};
use axum::Router;
use serde_json::{Value, json};
use uuid::Uuid;

use common::portal::{insert_portal_session, portal_call};
use common::team::{Org, org};
use common::{AuthApp, TestResponse, call};

fn gateway(app: &AuthApp, fake: Arc<FakeProvider>, embedding_model: &str) -> LlmGateway {
    LlmGateway::new(
        GatewaySettings {
            rate_per_minute: u32::MAX,
            monthly_token_budget: u64::MAX / 4,
            ..GatewaySettings::default()
        },
        Arc::new(StaticCredentialResolver::new(ProviderConfig {
            provider: ProviderKind::Fake,
            base_url: None,
            endpoint_source: EndpointSource::Operator,
            model: "fake-model".to_owned(),
            api_key: Secret::default(),
            embedding_model: Some(embedding_model.to_owned()),
            account_generation: None,
        })),
        Arc::new(InMemoryUsageStore::new()),
        app.clock.clone() as Arc<dyn Clock>,
    )
    .with_provider(fake)
    .with_authorization_pool(app.pool.clone())
}

/// A scored-to-be application of a candidate with a parsed resume and an active grant.
struct Fixture {
    app: AuthApp,
    org: Org,
    router: Router,
    fake: Arc<FakeProvider>,
    candidate: Uuid,
    job: Uuid,
    application: Uuid,
    grant: Uuid,
    parse: Uuid,
}

async fn fixture() -> Fixture {
    expiring_fixture(None).await
}

/// [`fixture`], with a grant that expires after `lifetime`.
async fn expiring_fixture(lifetime: Option<Duration>) -> Fixture {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let fake = Arc::new(FakeProvider::new());
    let router = app.router_with_gateway(gateway(&app, fake.clone(), "fake-embed"));
    let unit = format!("/v1/business-units/{}", org.unit);
    let post = async |path: String, body: Value| -> Uuid {
        let response = call(&router, "POST", &path, &org.owner_token, Some(body)).await;
        assert_eq!(response.status, 201, "{path}: {}", response.text);
        response.json()["id"].as_str().unwrap().parse().unwrap()
    };
    let candidate = post(
        format!("{unit}/candidates"),
        json!({"full_name": "Ana Souza", "email": "ana@example.com", "country_code": "US",
            "postal_code": "94103"}),
    )
    .await;
    let job = post(
        format!("{unit}/jobs"),
        json!({"title": "Engineer", "location_country_code": "US",
            "location_postal_code": "10001"}),
    )
    .await;
    ats_core::jobs::testing::set_job_status(
        &app.pool,
        ats_core::ids::JobId::from_uuid(job),
        ats_core::jobs::JobStatus::Open,
        app.clock.now(),
    )
    .await;
    let application = post(
        format!("{unit}/jobs/{job}/applications"),
        json!({"candidate_id": candidate}),
    )
    .await;
    let mut fixture = Fixture {
        app,
        org,
        router,
        fake,
        candidate,
        job,
        application,
        grant: Uuid::nil(),
        parse: Uuid::nil(),
    };
    fixture
        .criteria(&[("Rust", 60, true), ("Postgres", 40, false)])
        .await;
    let expires = lifetime.map(|lifetime| fixture.app.clock.now() + lifetime);
    fixture.grant = fixture
        .decision(Purpose::AiScoring, ConsentAction::Granted, expires)
        .await;
    fixture.parse = fixture.resume(&["Rust", "Cooking"]).await;
    fixture
}

impl Fixture {
    async fn scalar(&self, sql: &str) -> i64 {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let value = sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        value
    }

    async fn run(&self, sql: &str) {
        self.scalar(&format!(
            "WITH c AS ({sql} RETURNING 1) SELECT count(*) FROM c"
        ))
        .await;
    }

    async fn count(&self, from: &str) -> i64 {
        self.scalar(&format!("SELECT count(*) FROM {from}")).await
    }

    async fn criteria(&self, criteria: &[(&str, u8, bool)]) {
        let criteria: Vec<Value> = criteria
            .iter()
            .enumerate()
            .map(|(index, (name, weight, must_have))| {
                json!({ "id": Uuid::from_u128(index as u128 + 1), "name": name,
                    "weight": weight, "must_have": must_have })
            })
            .collect();
        self.run(&format!(
            "UPDATE jobs SET requirements_json =
                 jsonb_set(requirements_json, '{{criteria}}', '{}'::jsonb) WHERE id = '{}'",
            Value::Array(criteria),
            self.job
        ))
        .await;
    }

    async fn consent(&self, action: ConsentAction) -> Uuid {
        self.decision(Purpose::AiScoring, action, None).await
    }

    async fn decision(
        &self,
        purpose: Purpose,
        action: ConsentAction,
        expires: Option<jiff::Timestamp>,
    ) -> Uuid {
        append_consent(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            CandidateId::from_uuid(self.candidate),
            purpose,
            action,
            1,
            expires,
            self.app.clock.now(),
        )
        .await
        .id
        .as_uuid()
    }

    /// An accepted resume of the application, parsed under the current grant.
    async fn resume(&self, skills: &[&str]) -> Uuid {
        let (document, parse) = (Uuid::new_v4(), Uuid::new_v4());
        let (organization, unit) = (self.org.id.as_uuid(), self.org.unit.as_uuid());
        let (candidate, application) = (self.candidate, self.application);
        self.run(&format!(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, application_id, kind, object_key, content_kind, size_bytes,
                 sha256, created_at, channel, review_status)
             VALUES ('{document}', '{organization}', '{unit}', '{candidate}', '{application}',
                 'resume', 'org/{organization}/resumes/{document}', 'pdf', 10,
                 encode(sha256(convert_to('{document}', 'UTF8')), 'hex'), clock_timestamp(),
                 'staff_upload', 'accepted')"
        ))
        .await;
        let skills: Vec<Value> = skills
            .iter()
            .map(|name| json!({ "name": name, "windows": [{ "start": "2020-01" }] }))
            .collect();
        let profile = json!({ "version": 1, "positions": [], "skills": skills, "languages": [] });
        let grant = self.grant;
        self.run(&format!(
            "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, source_text,
                 source_text_sha256, parsed_profile_json, consent_grant_id, received_on,
                 created_at, completed_at)
             VALUES ('{parse}', '{organization}', '{unit}', '{candidate}', '{document}',
                 'succeeded', 'pdf_text', 'rp1', 'text', sha256(convert_to('text', 'UTF8')),
                 '{profile}'::jsonb, '{grant}', '2026-11-01', clock_timestamp(),
                 clock_timestamp())"
        ))
        .await;
        parse
    }

    async fn evaluate(&self) {
        self.evaluate_with(Arc::new(RecordingResumeQueue::default()))
            .await;
    }

    async fn evaluate_with(&self, queue: Arc<dyn ResumeQueue>) {
        self.jobs_with(queue)
            .evaluate(EvaluateFitInput {
                organization_id: self.org.id.as_uuid(),
                business_unit_id: self.org.unit.as_uuid(),
                application_id: self.application,
                in_bulk: false,
            })
            .await
            .expect("the job");
    }

    /// Runs `explain_application_fit_job` with an answer that quotes the resume.
    async fn explain(&self) {
        const LINE: &str = "Led the Rust services team.";
        self.run(&format!(
            "UPDATE resume_parses SET source_text = '{LINE}',
                 source_text_sha256 = sha256(convert_to('{LINE}', 'UTF8')) WHERE id = '{}'",
            self.parse
        ))
        .await;
        let citation = json!({ "source_type": "resume", "page": 1, "start": 0, "end": 0,
            "quote": LINE });
        let answer = json!({ "items": [{ "criterion_id": Uuid::from_u128(1),
            "dimension": "skill_relevance", "polarity": "supporting",
            "statement": "Led a team.", "citation": citation }] });
        self.fake.script(FakeStep::Respond(answer.to_string()));
        self.jobs()
            .explain(ExplainFitInput {
                organization_id: self.org.id.as_uuid(),
                business_unit_id: self.org.unit.as_uuid(),
                application_id: self.application,
            })
            .await
            .expect("the job");
    }

    fn jobs(&self) -> FitJobs {
        self.jobs_with(Arc::new(RecordingResumeQueue::default()))
    }

    fn jobs_with(&self, queue: Arc<dyn ResumeQueue>) -> FitJobs {
        FitJobs {
            pool: self.app.pool.clone(),
            keys: testing::digest_keys(),
            gateway: gateway(&self.app, self.fake.clone(), "fake-embed"),
            queue,
            clock: self.app.clock.clone(),
            lock_timeout: Duration::from_secs(10),
        }
    }

    fn path(&self, unit: BusinessUnitId, application: Uuid) -> String {
        format!("/v1/business-units/{unit}/applications/{application}/fit")
    }

    async fn get_on(&self, router: &Router) -> Value {
        let uri = self.path(self.org.unit, self.application);
        let response = call(router, "GET", &uri, &self.org.owner_token, None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    }

    async fn get(&self) -> Value {
        self.get_on(&self.router).await
    }

    async fn post(&self, unit: BusinessUnitId, application: Uuid) -> TestResponse {
        let uri = format!("{}/evaluate", self.path(unit, application));
        call(&self.router, "POST", &uri, &self.org.owner_token, None).await
    }

    async fn tasks(&self) -> i64 {
        self.count(&format!(
            "underway.task WHERE task_queue_name = '{EVALUATE_FIT_QUEUE}'
             AND input -> 'step_input' ->> 'application_id' = '{}'",
            self.application
        ))
        .await
    }
}

/// Nothing of an evaluation is in `body`, which gives `status` and `reason`.
fn assert_unscored(body: &Value, status: &str, reason: &str) {
    assert_eq!(body["status"], status, "{body}");
    assert_eq!(body["reason"], reason, "{body}");
    for member in [
        "score",
        "score_100",
        "tier",
        "subscores",
        "fit_raw",
        "settings",
        "resume_parse_id",
        "ai_audit_entry_id",
        "evaluated_at",
        "explanation",
    ] {
        assert!(body[member].is_null(), "{member}: {body}");
    }
    assert_eq!(body["criteria"], json!([]), "{body}");
}

#[tokio::test]
async fn a_current_evaluation_answers_every_member() {
    let f = fixture().await;
    assert_unscored(&f.get().await, "pending", "stale");
    f.evaluate().await;
    let body = f.get().await;
    assert_eq!(body["status"], "scored", "{body}");
    assert!(body["reason"].is_null());
    assert!(body["score"].is_string() && body["score_100"].is_u64() && body["tier"].is_string());
    assert!(body["subscores"]["overall_skill_sim"].is_u64(), "{body}");
    assert!(body["subscores"]["recent_skill_sim"].is_u64());
    assert!(body["subscores"]["seniority_fit"].is_null());
    assert!(body["fit_raw"].is_u64());
    assert_eq!(body["settings"]["recency_window_months"], 36);
    let criteria = body["criteria"].as_array().unwrap();
    assert_eq!(criteria.len(), 2);
    assert_eq!(criteria[0]["name"], "Rust");
    assert_eq!(criteria[0]["weight"], 60);
    assert_eq!(criteria[0]["must_have"], true);
    assert_eq!(criteria[0]["similarity"], 1000);
    assert_eq!(criteria[0]["best_skill"], "Rust");
    assert_eq!(criteria[0]["best_recent_skill"], "Rust");
    assert_eq!(criteria[0]["recency_factor"], 1000);
    assert_eq!(criteria[0]["months_since_used"], 0);
    assert_eq!(body["resume_parse_id"], f.parse.to_string());
    assert!(body["ai_audit_entry_id"].is_string());
    assert!(body["evaluated_at"].is_string());
    assert_eq!(body["distance"]["source"], "candidate", "{body}");
    assert_eq!(body["explanation"]["status"], "pending", "{body}");

    f.explain().await;
    let explanation = f.get().await["explanation"].clone();
    assert_eq!(explanation["status"], "succeeded", "{explanation}");
    assert_eq!(explanation["downgraded_count"], 0);
    assert_eq!(explanation["provider"], "fake");
    assert!(explanation["model"].is_string() && explanation["generated_at"].is_string());
    assert_eq!(explanation["items"][0]["statement"], "Led a team.");
    assert_eq!(
        explanation["items"][0]["citation"]["quote"],
        "Led the Rust services team."
    );
    let answered = f.get().await.to_string();
    assert!(!answered.contains("candidate_explanation_visible"));
}

#[tokio::test]
async fn an_evaluation_that_is_not_current_shows_nothing() {
    let f = fixture().await;
    f.evaluate().await;
    let card = async || {
        let uri = format!(
            "/v1/business-units/{}/applications/{}",
            f.org.unit, f.application
        );
        call(&f.router, "GET", &uri, &f.org.owner_token, None)
            .await
            .json()["fit"]
            .clone()
    };
    let same_as_card = async |status: &str, reason: &str| {
        let body = f.get().await;
        assert_unscored(&body, status, reason);
        let card = card().await;
        assert_eq!(
            (&body["status"], &body["reason"]),
            (&card["status"], &card["reason"])
        );
    };

    // Another settings version.
    f.run(&format!(
        "UPDATE jobs SET match_settings_version = match_settings_version + 1 WHERE id = '{}'",
        f.job
    ))
    .await;
    same_as_card("pending", "stale").await;
    f.run(&format!(
        "UPDATE jobs SET match_settings_version = match_settings_version - 1 WHERE id = '{}'",
        f.job
    ))
    .await;
    assert_eq!(f.get().await["status"], "scored");

    // Other criteria.
    f.criteria(&[("Go", 100, false)]).await;
    same_as_card("pending", "stale").await;
    f.criteria(&[("Rust", 60, true), ("Postgres", 40, false)])
        .await;

    // Another embedding configuration.
    let other = f
        .app
        .router_with_gateway(gateway(&f.app, f.fake.clone(), "other-embed"));
    assert_unscored(&f.get_on(&other).await, "pending", "stale");

    // A newer resume.
    f.resume(&["Haskell"]).await;
    same_as_card("pending", "stale").await;

    // A new grant before the late purge, then none.
    f.consent(ConsentAction::Withdrawn).await;
    same_as_card("not_scored", "no_consent").await;
    f.consent(ConsentAction::Granted).await;
    same_as_card("pending", "stale").await;
}

#[tokio::test]
async fn a_withdrawal_that_commits_while_the_read_waits_returns_nothing_of_it() {
    let f = fixture().await;
    f.evaluate().await;
    let mut holder = f.app.pool.begin().await.unwrap();
    for sql in [
        "SELECT set_config('talvoro.system_access', 'on', true)".to_owned(),
        format!(
            "SELECT id FROM candidates WHERE id = '{}' FOR UPDATE",
            f.candidate
        ),
    ] {
        sqlx::query(&sql).execute(&mut *holder).await.unwrap();
    }
    let (body, ()) = tokio::join!(f.get(), async {
        // Readiness is what the database reports, never a wait for a time.
        while f
            .count(
                "pg_stat_activity WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .await
            == 0
        {
            tokio::task::yield_now().await;
        }
        sqlx::query(&format!(
            "INSERT INTO privacy_consents
             SELECT (jsonb_populate_record(g, jsonb_build_object('id', gen_random_uuid(),
                 'action', 'withdrawn', 'expires_at', NULL,
                 'occurred_at', g.occurred_at + interval '1 second'))).*
             FROM privacy_consents g WHERE g.id = '{}'",
            f.grant
        ))
        .execute(&mut *holder)
        .await
        .unwrap();
        holder.commit().await.unwrap();
    });
    assert_unscored(&body, "not_scored", "no_consent");
}

#[derive(Debug)]
struct HideAll;

impl PiiMasker for HideAll {
    fn mask(&self, _: Viewer<'_>, _: BusinessUnitId, _: PiiField, _: &str) -> FieldView {
        FieldView::Masked
    }
}

#[tokio::test]
async fn a_masked_viewer_sees_no_skill_name_and_no_distance() {
    let f = fixture().await;
    f.evaluate().await;
    f.explain().await;
    let mut extensions = Extensions::community();
    extensions.pii_masker = Arc::new(HideAll);
    let mut state = AppState::new(f.app.pool.clone(), testing::digest_keys())
        .with_clock(f.app.clock.clone())
        .with_passwords(f.app.passwords.clone())
        .with_llm_gateway(gateway(&f.app, f.fake.clone(), "fake-embed"))
        .with_extensions(extensions);
    state.geocoder = Arc::new(ats_core::geo::FixturePostalGeocoder);
    let masked = ats_api::app::router(state, LayerConfig::default());
    let body = f.get_on(&masked).await;
    assert_eq!(body["status"], "scored", "{body}");
    assert_eq!(body["criteria"][0]["name"], "Rust");
    assert!(body["criteria"][0]["best_skill"].is_null(), "{body}");
    assert!(body["criteria"][0]["best_recent_skill"].is_null());
    assert!(body["distance"].is_null());
    assert!(!body.to_string().contains("Cooking"));
    let item = &body["explanation"]["items"][0];
    assert_eq!(item["polarity"], "supporting", "{body}");
    assert!(item["statement"].is_null(), "{body}");
    assert!(item["citation"].is_null());
    assert!(!body.to_string().contains("services team"));
}

#[tokio::test]
async fn two_requests_at_once_leave_one_task_and_pay_once() {
    let f = fixture().await;
    let (first, second) = tokio::join!(
        f.post(f.org.unit, f.application),
        f.post(f.org.unit, f.application)
    );
    assert_eq!((first.status.as_u16(), second.status.as_u16()), (202, 202));
    assert_eq!(f.tasks().await, 1);
    f.evaluate().await;
    let candidate_requests = f
        .fake
        .embed_requests()
        .iter()
        .filter(|request| {
            request
                .inputs
                .iter()
                .any(|input| input.to_lowercase().contains("cooking"))
        })
        .count();
    assert_eq!(candidate_requests, 1);

    // Once that task has ended, a request queues a new one.
    f.run("UPDATE underway.task SET state = 'succeeded' WHERE task_queue_name = 'fit.evaluate_application'")
        .await;
    assert_eq!(f.post(f.org.unit, f.application).await.status, 202);
    assert_eq!(f.tasks().await, 2);
}

/// The running task holds the request's key, so what it asks for itself takes none.
#[tokio::test]
async fn a_superseded_run_still_queues_its_follow_up_while_the_requested_task_runs() {
    let f = fixture().await;
    assert_eq!(f.post(f.org.unit, f.application).await.status, 202);
    f.run("UPDATE underway.task SET state = 'in_progress' WHERE task_queue_name = 'fit.evaluate_application'")
        .await;
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    f.fake.script_embed(EmbedStep::Gated {
        started: started.clone(),
        release: release.clone(),
    });
    let queues = ats_workers::resume_jobs::ResumeQueues::build(f.app.pool.clone())
        .await
        .expect("the queues");
    let change = async {
        started.notified().await;
        f.criteria(&[("Go", 100, true)]).await;
        release.notify_one();
    };
    tokio::join!(f.evaluate_with(Arc::new(queues)), change);
    assert_eq!(f.tasks().await, 2);
}

#[tokio::test]
async fn evaluate_enqueues_one_task_and_a_current_score_costs_no_call() {
    let f = fixture().await;
    let response = f.post(f.org.unit, f.application).await;
    assert_eq!(response.status, 202, "{}", response.text);
    assert_eq!(f.tasks().await, 1);
    f.evaluate().await;
    let calls = f.fake.embed_requests().len();
    let audited = f.count("ai_scoring_audit_logs").await;
    assert_eq!(f.post(f.org.unit, f.application).await.status, 202);
    f.evaluate().await;
    assert_eq!(f.fake.embed_requests().len(), calls);
    assert_eq!(f.count("ai_scoring_audit_logs").await, audited);
}

#[tokio::test]
async fn a_request_by_staff_starts_with_fresh_claims() {
    let f = fixture().await;
    f.run(&format!(
        "INSERT INTO ai_fit_call_claims (id, organization_id, business_unit_id, candidate_id,
             application_id, purpose, input_hash, calls)
         SELECT gen_random_uuid(), organization_id, business_unit_id, candidate_id, id, p,
             sha256('inputs'), 5
         FROM applications, unnest(ARRAY['fit.embed', 'fit.explain']) p WHERE id = '{}'",
        f.application
    ))
    .await;
    assert_eq!(f.post(f.org.unit, f.application).await.status, 202);
    assert_eq!(f.count("ai_fit_call_claims").await, 0);
}

#[tokio::test]
async fn evaluate_without_a_grant_is_refused_and_enqueues_nothing() {
    let f = fixture().await;
    f.consent(ConsentAction::Withdrawn).await;
    let response = f.post(f.org.unit, f.application).await;
    assert_eq!(response.status, 409, "{}", response.text);
    assert_eq!(
        response.json()["type"],
        "urn:talvoro:problem:consent-required"
    );
    assert_eq!(response.json()["code"], "ai_scoring");
    assert_eq!(f.tasks().await, 0);
}

#[tokio::test]
async fn another_unit_and_organization_reach_no_application() {
    let f = fixture().await;
    let other = org(&f.app, "globex").await;
    let response = call(
        &f.router,
        "POST",
        "/v1/business-units",
        &f.org.owner_token,
        Some(json!({"name": "Second", "country_code": "US"})),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.text);
    let second: Uuid = response.json()["id"].as_str().unwrap().parse().unwrap();
    for (unit, application, token) in [
        (
            BusinessUnitId::from_uuid(second),
            f.application,
            &f.org.owner_token,
        ),
        (other.unit, f.application, &other.owner_token),
        (f.org.unit, Uuid::new_v4(), &f.org.owner_token),
    ] {
        let get = f.path(unit, application);
        let response = call(&f.router, "GET", &get, token, None).await;
        assert_eq!(response.status, 404, "{get}: {}", response.text);
        let post = format!("{get}/evaluate");
        let response = call(&f.router, "POST", &post, token, None).await;
        assert_eq!(response.status, 404, "{post}: {}", response.text);
    }
    assert_eq!(f.tasks().await, 0);
}

/// How a grant ends.
#[derive(Debug, Clone, Copy)]
enum End {
    Portal,
    Staff,
    Expiry,
    /// An erasure that a legal hold defers.
    HeldErasure,
}

const ENDS: [End; 4] = [End::Portal, End::Staff, End::Expiry, End::HeldErasure];

/// The grant of an expiring fixture.
const LIFETIME: Duration = Duration::from_secs(60);

impl Fixture {
    /// A portal decision of the candidate; its status.
    async fn portal_decision(&self, purpose: Purpose, action: &str) -> u16 {
        let (_, token) = common::portal::insert_portal_session(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            CandidateId::from_uuid(self.candidate),
            "evidence-fit@ats.veytor.test",
            self.app.clock.now(),
        )
        .await;
        let cookie = token.cookie_value();
        let me =
            common::portal::portal_call(&self.router, "GET", "/v1/portal/me", cookie, None).await;
        assert_eq!(me.status, 200, "{}", me.text);
        let notice = me.json()["notices"][purpose.as_str()].clone();
        common::portal::portal_call(
            &self.router,
            "PUT",
            &format!("/v1/portal/consents/{}", purpose.as_str()),
            cookie,
            Some(
                json!({ "action": action, "notice_version": notice["version"],
                "notice_sha256": notice["sha256"] }),
            ),
        )
        .await
        .status
        .as_u16()
    }

    /// Ends the grant of `purpose`. Returns whether the change was written.
    async fn end(&self, end: End, purpose: Purpose) -> bool {
        match end {
            End::Portal => self.portal_decision(purpose, "withdraw").await == 200,
            End::Staff => {
                let uri = format!(
                    "/v1/business-units/{}/candidates/{}/consents/{}/withdrawal",
                    self.org.unit,
                    self.candidate,
                    purpose.as_str()
                );
                let today = self.app.clock.now().to_string()[..10].to_owned();
                let body = json!({ "received_via": "in_person", "received_on": today,
                    "identity_checked": true });
                call(
                    &self.router,
                    "POST",
                    &uri,
                    &self.org.owner_token,
                    Some(body),
                )
                .await
                .status
                    == 200
            }
            End::Expiry => {
                self.app.clock.advance(LIFETIME * 2);
                let erasure = Erasure::new(self.app.pool.clone(), testing::digest_keys());
                sweep_organization(&erasure, self.org.id, self.app.clock.now())
                    .await
                    .is_ok()
            }
            End::HeldErasure => {
                let uri = format!(
                    "/v1/business-units/{}/candidates/{}/erasure",
                    self.org.unit, self.candidate
                );
                let response = call(
                    &self.router,
                    "POST",
                    &uri,
                    &self.org.owner_token,
                    Some(json!({ "confirm": true })),
                )
                .await;
                response.status.is_success() && response.json()["status"] == "scheduled"
            }
        }
    }

    async fn queued_purges(&self) -> i64 {
        self.count("underway.task WHERE task_queue_name = 'resumes.purge_ai_derived'")
            .await
    }

    /// A second job with an application of the candidate.
    async fn second_application(&self) -> (Uuid, Uuid) {
        let unit = format!("/v1/business-units/{}", self.org.unit);
        let post = async |path: String, body: Value| -> Uuid {
            let token = &self.org.owner_token;
            let response = call(&self.router, "POST", &path, token, Some(body)).await;
            assert_eq!(response.status, 201, "{path}: {}", response.text);
            response.json()["id"].as_str().unwrap().parse().unwrap()
        };
        let job = post(
            format!("{unit}/jobs"),
            json!({"title": "Designer", "location_country_code": "US",
                "location_postal_code": "10001"}),
        )
        .await;
        ats_core::jobs::testing::set_job_status(
            &self.app.pool,
            ats_core::ids::JobId::from_uuid(job),
            ats_core::jobs::JobStatus::Open,
            self.app.clock.now(),
        )
        .await;
        let application = post(
            format!("{unit}/jobs/{job}/applications"),
            json!({"candidate_id": self.candidate}),
        )
        .await;
        (job, application)
    }

    /// The `fit` of the only card on the board of the first job.
    async fn card_fit(&self) -> Value {
        let uri = format!(
            "/v1/business-units/{}/jobs/{}/pipeline",
            self.org.unit, self.job
        );
        let response = call(&self.router, "GET", &uri, &self.org.owner_token, None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()["stages"][0]["items"][0]["fit"].clone()
    }

    /// The `candidates_changed` events that name `application` of `job` and no stage.
    async fn changed(&self, job: Uuid, application: Uuid) -> i64 {
        self.count(&format!(
            "pipeline_events WHERE kind = 'candidates_changed' AND job_id = '{job}'
                 AND application_ids = ARRAY['{application}']::uuid[] AND stage_ids = '{{}}'"
        ))
        .await
    }

    async fn all_changed(&self) -> i64 {
        self.count("pipeline_events WHERE kind = 'candidates_changed'")
            .await
    }
}

#[tokio::test]
async fn the_end_of_the_scoring_consent_tells_every_open_board() {
    for end in ENDS {
        let f = expiring_fixture(Some(LIFETIME)).await;
        let (job, application) = f.second_application().await;
        f.evaluate().await;
        assert!(f.card_fit().await["score"].is_string(), "{end:?}");
        // The first score of the card told the boards of its job.
        assert_eq!(f.changed(f.job, f.application).await, 1, "{end:?}");
        assert_eq!(f.all_changed().await, 1, "{end:?}");

        assert!(f.end(end, Purpose::AiScoring).await, "{end:?}");

        assert_eq!(f.changed(f.job, f.application).await, 2, "{end:?}");
        assert_eq!(f.changed(job, application).await, 1, "{end:?}");
        assert_eq!(f.all_changed().await, 3, "{end:?}");
        assert!(f.card_fit().await["score"].is_null(), "{end:?}");
        if matches!(end, End::HeldErasure) {
            assert_eq!(f.queued_purges().await, 1);
        }
    }
}

#[tokio::test]
async fn a_held_erasure_without_a_scoring_grant_queues_no_purge_and_writes_no_event() {
    let f = fixture().await;
    f.consent(ConsentAction::Withdrawn).await;

    assert!(f.end(End::HeldErasure, Purpose::AiScoring).await);

    assert_eq!(f.queued_purges().await, 0);
    assert_eq!(f.all_changed().await, 0);
}

#[tokio::test]
async fn a_rolled_back_end_of_consent_leaves_no_event() {
    for end in ENDS {
        let f = expiring_fixture(Some(LIFETIME)).await;
        // Fails at the commit, after everything the transaction wrote.
        for sql in [
            "CREATE FUNCTION refuse_end() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE EXCEPTION 'refused'; END $$",
            "CREATE CONSTRAINT TRIGGER refuse_end AFTER INSERT ON privacy_consents
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION refuse_end()",
        ] {
            sqlx::query(sql).execute(&f.app.pool).await.unwrap();
        }
        let ledger = f.count("privacy_consents").await;
        f.end(end, Purpose::AiScoring).await;
        assert_eq!(f.count("privacy_consents").await, ledger, "{end:?}");
        assert_eq!(f.all_changed().await, 0, "{end:?}");
    }
}

#[tokio::test]
async fn a_grant_and_the_end_of_another_purpose_write_no_event() {
    // An erasure withdraws every purpose, so it has its own test below.
    for end in [End::Portal, End::Staff, End::Expiry] {
        let f = fixture().await;
        let expires = f.app.clock.now() + LIFETIME;
        f.decision(Purpose::TalentPool, ConsentAction::Granted, Some(expires))
            .await;
        let ledger = f.count("privacy_consents").await;
        assert!(f.end(end, Purpose::TalentPool).await, "{end:?}");
        assert_eq!(f.count("privacy_consents").await, ledger + 1, "{end:?}");
        assert_eq!(f.all_changed().await, 0, "{end:?}");
    }
    let f = fixture().await;
    f.consent(ConsentAction::Withdrawn).await;
    let ledger = f.count("privacy_consents").await;
    assert_eq!(f.portal_decision(Purpose::AiScoring, "grant").await, 200);
    assert_eq!(f.count("privacy_consents").await, ledger + 1);
    assert_eq!(f.all_changed().await, 0);
}

/// The entries of the score and of the explanation name their parse in the erasable payload
/// only, so both leave the candidate's reads with the document's address.
#[tokio::test]
async fn score_and_explanation_entries_of_a_previous_address_are_not_read_by_the_candidate() {
    let f = fixture().await;
    f.evaluate().await;
    f.explain().await;
    let entries = "ai_scoring_audit_logs WHERE feature IN ('fit.score', 'fit.explain')";
    assert_eq!(f.count(entries).await, 2);
    let digest = hex::encode(
        testing::digest_keys()
            .proof_key_digest(f.org.id, ProofKind::Email, "ana@example.com")
            .to_array(),
    );
    f.run(&format!(
        "UPDATE candidate_documents SET channel = 'inbound_email',
             sender_key_digest = decode('{digest}', 'hex')"
    ))
    .await;

    let (_files, exporter) = common::router_with_stored_files(&f.app).await;

    let features = async || {
        let (_, token) = insert_portal_session(
            &f.app.pool,
            f.org.id,
            f.org.unit,
            CandidateId::from_uuid(f.candidate),
            "session@ats.veytor.test",
            f.app.clock.now(),
        )
        .await;
        let session = token.cookie_value();
        let me = portal_call(&f.app.router, "GET", "/v1/portal/me", session, None).await;
        assert_eq!(me.status, 200, "{}", me.text);
        let export = portal_call(&exporter, "GET", "/v1/portal/export", session, None).await;
        assert_eq!(export.status, 200, "{}", export.text);
        [me.json(), export.json()].map(|body| {
            let mut features: Vec<String> = body["ai_evaluations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry["feature"].as_str().unwrap().to_owned())
                .collect();
            features.sort();
            features
        })
    };
    let both = vec!["fit.explain".to_owned(), "fit.score".to_owned()];
    assert_eq!(features().await, [both.clone(), both]);

    let corrected = call(
        &f.router,
        "PATCH",
        &format!(
            "/v1/business-units/{}/candidates/{}",
            f.org.unit, f.candidate
        ),
        &f.org.owner_token,
        Some(json!({ "email": "new@example.com" })),
    )
    .await;
    assert_eq!(corrected.status, 200, "{}", corrected.text);
    assert_eq!(features().await, [Vec::<String>::new(), Vec::new()]);
}
