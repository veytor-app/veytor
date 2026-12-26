//! A bulk move reads its answer in sets: the statements it runs do not grow with the number of
//! applications, and each item is what the single read of that application answers.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::Clock;
use ats_core::ai::{
    EndpointSource, FakeProvider, GatewaySettings, InMemoryUsageStore, LlmGateway, ProviderConfig,
    ProviderKind, StaticCredentialResolver,
};
use ats_core::country_packs::Purpose;
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::fit::job::FitJobs;
use ats_core::ids::{BusinessUnitId, CandidateId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::queue::EvaluateFitInput;
use ats_core::secret::Secret;
use ats_core::testing::resumes::RecordingResumeQueue;
use ats_core::testing::{self, ai_feature::append_consent};
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use uuid::Uuid;

use common::team::{Org, org};
use common::{AuthApp, call};

thread_local! {
    /// The statements this test's thread has run (a test runs on one thread).
    static STATEMENTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

struct StatementCounter;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for StatementCounter {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            STATEMENTS.with(|count| count.set(count.get() + 1));
        }
    }
}

/// Counts every statement sqlx runs, whichever module wrote it.
fn count_statements() {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let counter = StatementCounter.with_filter(
            tracing_subscriber::filter::Targets::new()
                .with_target("sqlx::query", tracing::Level::DEBUG),
        );
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(counter))
            .expect("one global subscriber");
    });
}

#[derive(Debug)]
struct HideAll;

impl PiiMasker for HideAll {
    fn mask(&self, _: Viewer<'_>, _: BusinessUnitId, _: PiiField, _: &str) -> FieldView {
        FieldView::Masked
    }
}

struct Applied {
    application: Uuid,
    candidate: Uuid,
}

struct Fixture {
    app: AuthApp,
    org: Org,
    router: Router,
    job: Uuid,
    from_stage: Uuid,
    to_stage: Uuid,
    applications: Vec<Applied>,
}

fn gateway(app: &AuthApp) -> LlmGateway {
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
            embedding_model: Some("fake-embed".to_owned()),
            account_generation: None,
        })),
        Arc::new(InMemoryUsageStore::new()),
        app.clock.clone() as Arc<dyn Clock>,
    )
    .with_provider(Arc::new(FakeProvider::new()))
    .with_authorization_pool(app.pool.clone())
}

impl Fixture {
    /// `count` applications of one job, each with a resume, a fit evaluation and a confirmed
    /// Fast Apply submission, and a target stage that runs an automation on entry.
    async fn new(count: usize) -> Self {
        count_statements();
        let app = AuthApp::new().await;
        let org = org(&app, "acme").await;
        let router = app.router_with_gateway(gateway(&app));
        let unit = format!("/v1/business-units/{}", org.unit);
        let token = org.owner_token.clone();
        let post = async |path: String, body: Value| -> Uuid {
            let response = call(&router, "POST", &path, &token, Some(body)).await;
            assert_eq!(response.status, 201, "{path}: {}", response.text);
            response.json()["id"].as_str().unwrap().parse().unwrap()
        };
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
        let stages = call(
            &router,
            "GET",
            &format!("{unit}/jobs/{job}/stages"),
            &token,
            None,
        )
        .await;
        let stages = stages.json();
        let to_stage: Uuid = stages["items"][1]["id"].as_str().unwrap().parse().unwrap();
        let entered = call(
            &router,
            "PATCH",
            &format!("{unit}/jobs/{job}/stages/{to_stage}"),
            &token,
            Some(
                json!({"entry_automations": [{"type": "notify_users", "user_ids": [org.owner]}],
                "expected_entry_automations": []}),
            ),
        )
        .await;
        assert_eq!(entered.status, 200, "{}", entered.text);

        let mut fixture = Self {
            app,
            org,
            router: router.clone(),
            job,
            from_stage: Uuid::nil(),
            to_stage,
            applications: Vec::new(),
        };
        fixture
            .run(&format!(
                "UPDATE jobs SET requirements_json = jsonb_set(requirements_json, '{{criteria}}',
                     '[{{\"id\": \"{}\", \"name\": \"Rust\", \"weight\": 100,
                        \"must_have\": true}}]'::jsonb) WHERE id = '{job}'",
                Uuid::from_u128(1)
            ))
            .await;
        for index in 0..count {
            // Every other candidate gives no postal code, so the distance comes from the resume.
            let mut body = json!({"full_name": format!("Person {index}"),
                "email": format!("person{index}@example.com"), "country_code": "US",
                "linkedin_url": format!("https://www.linkedin.com/in/person-{index}")});
            if index % 2 == 0 {
                body["postal_code"] = json!("94103");
            }
            let candidate = post(format!("{unit}/candidates"), body).await;
            let application = post(
                format!("{unit}/jobs/{job}/applications"),
                json!({"candidate_id": candidate}),
            )
            .await;
            fixture.applications.push(Applied {
                application,
                candidate,
            });
        }
        for index in 0..count {
            fixture.complete(index).await;
        }
        let first = fixture.applications[0].application;
        let body = fixture.read(&router, first).await;
        fixture.from_stage = body["stage_id"].as_str().unwrap().parse().unwrap();
        fixture
    }

    /// A router on a pool of one connection, for counting statements. SQLx looks types up once
    /// per connection and the counter sees those queries, so a move on a connection the warm-up
    /// did not prepare would count more.
    async fn one_connection_router(&self) -> Router {
        let mut settings = self.app.test_db.settings();
        settings.max_connections = 1;
        let pool = ats_core::db::connect(&settings).await.expect("connect");
        self.app.router_on(&pool)
    }

    async fn run(&self, sql: &str) {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn complete(&self, index: usize) {
        let Applied {
            application,
            candidate,
        } = self.applications[index];
        let (organization, unit) = (self.org.id.as_uuid(), self.org.unit.as_uuid());
        let job = self.job;
        let grant = append_consent(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            CandidateId::from_uuid(candidate),
            Purpose::AiScoring,
            ConsentAction::Granted,
            1,
            None,
            self.app.clock.now(),
        )
        .await
        .id
        .as_uuid();
        let document = Uuid::new_v4();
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
        let profile = json!({ "version": 1, "positions": [], "languages": [],
            "location": { "country_code": "US", "postal_code": "60601" },
            "skills": [{ "name": "Rust", "windows": [{ "start": "2020-01" }] }] });
        self.run(&format!(
            "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, source_text,
                 source_text_sha256, parsed_profile_json, consent_grant_id, received_on,
                 created_at, completed_at)
             VALUES (gen_random_uuid(), '{organization}', '{unit}', '{candidate}', '{document}',
                 'succeeded', 'pdf_text', 'rp1', 'text', sha256(convert_to('text', 'UTF8')),
                 '{profile}'::jsonb, '{grant}', '2026-11-01', clock_timestamp(),
                 clock_timestamp())"
        ))
        .await;
        // The submission typed the profile URL of the neighbour: a duplicate hint.
        let neighbour = index ^ 1;
        let contact = json!({ "full_name": format!("Person {index}"),
            "email": format!("person{index}@example.com"),
            "linkedin_url": format!("https://www.linkedin.com/in/person-{neighbour}") });
        self.run(&format!(
            "INSERT INTO application_submissions (id, organization_id, business_unit_id, job_id,
                 reference, contact_key_kind, contact_key_digest, submitted_contact, upload,
                 knockout_answers, knockout_flagged, privacy_notice, form_revision, source,
                 pending_consents, created_at, confirmed_at, confirmed_via, kind, candidate_id,
                 application_id, document_id)
             VALUES (gen_random_uuid(), '{organization}', '{unit}', '{job}',
                 upper(substr(md5('{application}'), 1, 8)), 'email',
                 sha256(convert_to('k', 'UTF8')), '{contact}', '{{}}', '[]', false,
                 '{{\"pack\": \"us\", \"version\": 1, \"locale\": \"en-US\", \"sha256\": \"a\"}}', '1',
                 'career_site', '[]', now(), now(), 'email_link', 'initial', '{candidate}',
                 '{application}', '{document}')"
        ))
        .await;
        // The first two and two of the others were referred.
        if index < 4 {
            let link = Uuid::new_v4();
            let owner = self.org.owner.as_uuid();
            if index == 0 {
                self.run(&format!(
                    "INSERT INTO referral_links (id, organization_id, business_unit_id, job_id,
                         referrer_user_id, code, created_at)
                     VALUES ('{link}', '{organization}', '{unit}', '{job}', '{owner}',
                         'abcdefghijklmnopqrstuv', now())"
                ))
                .await;
            }
            self.run(&format!(
                "UPDATE applications SET source = 'referral', referral_link_id =
                     (SELECT id FROM referral_links WHERE job_id = '{job}')
                 WHERE id = '{application}'"
            ))
            .await;
        }
        FitJobs {
            pool: self.app.pool.clone(),
            keys: testing::digest_keys(),
            gateway: gateway(&self.app),
            queue: Arc::new(RecordingResumeQueue::default()),
            clock: self.app.clock.clone(),
            lock_timeout: Duration::from_secs(10),
        }
        .evaluate(EvaluateFitInput {
            organization_id: organization,
            business_unit_id: unit,
            application_id: application,
            in_bulk: false,
        })
        .await
        .expect("the fit job");
    }

    async fn read(&self, router: &Router, application: Uuid) -> Value {
        let uri = format!(
            "/v1/business-units/{}/applications/{application}",
            self.org.unit
        );
        let response = call(router, "GET", &uri, &self.org.owner_token, None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    }

    /// Moves `applications` to the target stage and returns the items and the statement count.
    async fn move_all(&self, router: &Router, applications: &[Uuid]) -> (Vec<Value>, u64) {
        self.move_with(router, None, applications).await
    }

    /// [`Self::move_all`] with `key`, or with the owner's session.
    async fn move_with(
        &self,
        router: &Router,
        key: Option<&str>,
        applications: &[Uuid],
    ) -> (Vec<Value>, u64) {
        let uri = format!(
            "/v1/business-units/{}/jobs/{}/applications/move-stage",
            self.org.unit, self.job
        );
        let items: Vec<Value> = applications
            .iter()
            .map(|id| {
                json!({ "application_id": id, "from_stage_id": self.from_stage,
                    "expected_revision": 0 })
            })
            .collect();
        let body = json!({ "to_stage_id": self.to_stage, "items": items });
        let before = STATEMENTS.with(std::cell::Cell::get);
        let response = match key {
            None => call(router, "POST", &uri, &self.org.owner_token, Some(body)).await,
            Some(key) => {
                let request = Request::builder()
                    .method("POST")
                    .uri(&uri)
                    .header("authorization", format!("Bearer {key}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap();
                common::send(router, request).await
            }
        };
        let statements = STATEMENTS.with(std::cell::Cell::get) - before;
        assert_eq!(response.status, 200, "{}", response.text);
        (
            response.json()["items"].as_array().unwrap().clone(),
            statements,
        )
    }

    fn ids(&self, range: std::ops::Range<usize>) -> Vec<Uuid> {
        self.applications[range]
            .iter()
            .map(|applied| applied.application)
            .collect()
    }
}

#[tokio::test]
async fn a_bulk_move_runs_as_many_statements_for_100_applications_as_for_2() {
    let f = Fixture::new(104).await;
    let router = f.one_connection_router().await;
    // The first request also prepares the queue and the connection.
    f.move_all(&router, &f.ids(0..2)).await;

    let (_, two) = f.move_all(&router, &f.ids(2..4)).await;
    let (items, hundred) = f.move_all(&router, &f.ids(4..104)).await;

    println!("statements of a bulk move: {two} for 2, {hundred} for 100");
    assert_eq!(items.len(), 100);
    assert_eq!(two, hundred, "the statements grow with the applications");
}

#[tokio::test]
async fn a_keys_bulk_move_runs_as_many_statements_for_100_applications_as_for_2() {
    let f = Fixture::new(104).await;
    let body = json!({"name": "Integration", "grant": {"role": "admin"}});
    let token = &f.org.owner_token;
    let response = call(&f.router, "POST", "/v1/api-keys", token, Some(body)).await;
    assert_eq!(response.status, 201, "{}", response.text);
    let key = response.json()["key"].as_str().unwrap().to_owned();
    let router = f.one_connection_router().await;
    f.move_with(&router, Some(&key), &f.ids(0..2)).await;

    let (_, two) = f.move_with(&router, Some(&key), &f.ids(2..4)).await;
    let (items, hundred) = f.move_with(&router, Some(&key), &f.ids(4..104)).await;

    assert_eq!(items.len(), 100);
    assert_eq!(two, hundred, "the statements grow with the applications");
}

#[tokio::test]
async fn each_item_of_a_bulk_move_is_the_single_read_of_its_application() {
    let f = Fixture::new(8).await;
    let mut hidden = f.ids(4..8);
    hidden.reverse();
    let mut shown = f.ids(0..4);
    shown.reverse();
    let masked = f.app.router_with_masker(Arc::new(HideAll));

    for (router, ids, restricted) in [(&f.router, shown, false), (&masked, hidden, true)] {
        let (items, _) = f.move_all(router, &ids).await;
        assert_eq!(items.len(), ids.len());
        for (item, id) in items.iter().zip(&ids) {
            assert_eq!(item["id"], json!(id), "the order of the request");
            assert_eq!(*item, f.read(router, *id).await);
            assert!(!item["automation_runs"].as_array().unwrap().is_empty());
            assert!(!item["history"].as_array().unwrap().is_empty());
            assert!(item["resume_document_id"].is_string(), "{item}");
            let submission = &item["intake"]["submissions"][0];
            assert_eq!(submission["document_id"], item["resume_document_id"]);
            if restricted {
                assert_eq!(item["masked_fields"], json!(["distance"]), "{item}");
                assert!(item["distance"].is_null());
                assert!(item["candidate"]["email"].is_null());
                assert!(submission["submitted_contact"]["linkedin_url"].is_null());
                assert_eq!(submission["duplicate_hints"], json!([]));
            } else {
                assert!(item["distance"]["value"].is_number(), "{item}");
                assert_eq!(item["fit"]["status"], "scored", "{item}");
                let index = f
                    .applications
                    .iter()
                    .position(|applied| applied.application == *id)
                    .unwrap();
                assert_eq!(
                    submission["duplicate_hints"],
                    json!([{ "candidate_id": f.applications[index ^ 1].candidate,
                        "keys": ["linkedin_url"] }]),
                );
                assert_eq!(item["intake"]["referral"].is_object(), index < 4, "{item}");
            }
        }
    }
}
