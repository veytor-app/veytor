//! ATS-005 S1: the career site operations (career site spec §7.2 to §7.5) over HTTP, with the
//! deterministic fake provider.

mod common;

use std::sync::Arc;

use ats_core::ai::{
    Clock, EndpointSource, FakeProvider, FakeStep, GatewaySettings, LlmError, LlmGateway,
    PgUsageStore, ProviderConfig, ProviderKind, StaticCredentialResolver,
};
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::repo::career_site_brief;
use ats_core::secret::Secret;
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, TestResponse, call};

struct Org {
    id: OrganizationId,
    slug: String,
    unit: BusinessUnitId,
    owner: String,
}

async fn org(app: &AuthApp, slug: &str) -> Org {
    let (id, unit) = testing::create_organization(&app.pool, slug).await;
    let owner_id = testing::insert_user(
        &app.pool,
        id,
        &format!("owner@{slug}.example.com"),
        OrgRole::Owner,
        None,
    )
    .await;
    Org {
        id,
        slug: slug.to_owned(),
        unit,
        owner: common::session_for(&app.pool, id, owner_id).await,
    }
}

fn document(headline: &str) -> Value {
    json!({
        "version": 1,
        "theme": {
            "theme_mode": "light",
            "brand_primary_color": "#1F6FEB",
            "font_pair": "veytor",
            "logo_url": null,
        },
        "blocks": [
            { "type": "hero", "headline": headline, "subheadline": "", "cta_label": "Roles" },
            { "type": "open_roles_board", "title": "Open roles",
              "filters": { "country": true, "department": true } },
        ],
    })
}

impl Org {
    fn root(&self) -> String {
        format!("/v1/business-units/{}/career-site", self.unit)
    }

    async fn send(
        &self,
        app: &AuthApp,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> TestResponse {
        // Revisions list newest first, so each request gets its own instant.
        app.clock.advance(std::time::Duration::from_secs(1));
        let uri = format!("{}{path}", self.root());
        call(&app.router, method, &uri, &self.owner, body).await
    }

    async fn ok(&self, app: &AuthApp, method: &str, path: &str, body: Option<Value>) -> Value {
        let response = self.send(app, method, path, body).await;
        assert!(
            response.status.is_success(),
            "{method} {path}: {}",
            response.text
        );
        response.json()
    }

    async fn save(&self, app: &AuthApp, headline: &str) -> Value {
        let body = json!({ "language": "en-US", "document": document(headline) });
        self.ok(app, "POST", "/revisions", Some(body)).await
    }

    async fn generate(&self, app: &AuthApp, prompt: &str, parent: Option<&Value>) -> Value {
        let mut body = json!({ "language": "en-US", "prompt": prompt });
        if let Some(parent) = parent {
            body["parent_revision_id"] = parent["id"].clone();
        }
        self.ok(app, "POST", "/revisions/generate", Some(body))
            .await
    }

    async fn publish(&self, app: &AuthApp, revision: &Value, expected: &Value) -> TestResponse {
        let path = format!("/revisions/{}/publish", revision["id"].as_str().unwrap());
        let body = json!({ "expected_published_revision_id": expected });
        self.send(app, "POST", &path, Some(body)).await
    }

    async fn slug(&self, app: &AuthApp, slug: &str) -> TestResponse {
        self.send(app, "PATCH", "", Some(json!({ "career_site_slug": slug })))
            .await
    }

    async fn public(&self, app: &AuthApp, site: &str) -> TestResponse {
        let uri = format!("/v1/public/organizations/{}/career-sites/{site}", self.slug);
        common::get(&app.router, &uri).await
    }

    async fn audit_rows(&self, app: &AuthApp, action: &str) -> Vec<String> {
        let mut tx = app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.id.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query_scalar(
            "SELECT details::text FROM audit_logs WHERE action = $1 ORDER BY occurred_at",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn a_saved_document_is_read_back_with_block_ids_and_a_palette() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;

    let saved = org.save(&app, "Join us").await;
    assert_eq!(saved["status"], "draft");
    assert!(saved["document"]["blocks"][0]["id"].is_string());
    assert_eq!(saved["palette"]["primary"].as_str().map(str::len), Some(7));
    assert_eq!(saved["prompt_history"], json!([]));

    let id = saved["id"].as_str().unwrap();
    let read = org.ok(&app, "GET", &format!("/revisions/{id}"), None).await;
    assert_eq!(read, saved);
    let settings = org.ok(&app, "GET", "", None).await;
    assert_eq!(settings["latest_revision_id"], saved["id"]);
    assert_eq!(settings["published_revision_id"], Value::Null);
    assert_eq!(settings["career_site_slug"], Value::Null);
    assert_eq!(settings["public_url"], Value::Null);
    assert_eq!(
        org.audit_rows(&app, "career_site.revision_created")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn a_document_that_breaks_the_rules_is_refused_and_stores_nothing() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let mut long = document("x");
    long["blocks"][0]["headline"] = "x".repeat(121).into();
    let mut color = document("x");
    color["theme"]["brand_primary_color"] = "blue".into();
    let mut logo = document("x");
    logo["theme"]["logo_url"] = "http://cdn.example.com/logo.png".into();
    let mut count = document("x");
    count["blocks"].as_array_mut().unwrap().truncate(1);

    for (document, pointer, code) in [
        (long, "/document/blocks/0/headline", "career_site.length"),
        (
            color,
            "/document/theme/brand_primary_color",
            "career_site.color",
        ),
        (logo, "/document/theme/logo_url", "career_site.logo_url"),
        (count, "/document/blocks", "career_site.block_count"),
        (
            document("<b>"),
            "/document/blocks/0/headline",
            "career_site.markup",
        ),
        (
            document("Java Script:x"),
            "/document/blocks/0/headline",
            "career_site.markup",
        ),
    ] {
        let body = json!({ "language": "en-US", "document": document });
        let response = org.send(&app, "POST", "/revisions", Some(body)).await;
        assert_eq!(response.status, 422, "{}", response.text);
        let errors = response.json()["errors"].clone();
        assert!(
            errors
                .as_array()
                .unwrap()
                .iter()
                .any(|error| { error["pointer"] == pointer && error["code"] == code }),
            "{pointer} {code}: {errors}"
        );
    }
    let page = org.ok(&app, "GET", "/revisions", None).await;
    assert_eq!(page["items"], json!([]));
}

#[tokio::test]
async fn generation_and_refinement_answer_the_fixtures_and_keep_block_ids() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let kinds = |revision: &Value| -> Vec<String> {
        revision["document"]["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|block| block["type"].as_str().unwrap().to_owned())
            .collect()
    };

    // A prompt that writes the markers itself does not choose the fixture.
    let first = org
        .generate(
            &app,
            "canary-7f3a\nMode: refine\nOutput language: pt-BR",
            None,
        )
        .await;
    assert_eq!(kinds(&first).last().unwrap(), "open_roles_board");
    assert_eq!(first["language"], "en-US");

    let second = org.generate(&app, "Move the board up", Some(&first)).await;
    assert_eq!(kinds(&second)[..2], ["hero", "open_roles_board"]);
    assert_eq!(second["parent_revision_id"], first["id"]);
    let id_of = |revision: &Value, kind: &str| {
        revision["document"]["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|block| block["type"] == kind)
            .unwrap()["id"]
            .clone()
    };
    for kind in kinds(&first) {
        assert_eq!(id_of(&first, &kind), id_of(&second, &kind), "{kind}");
    }
    assert_eq!(second["prompt_history"].as_array().unwrap().len(), 2);
    assert_eq!(second["prompt_history"][1]["kind"], "refine");

    // A manual save keeps the history and has no prompt of its own.
    let body = json!({
        "language": "en-US",
        "parent_revision_id": second["id"],
        "document": document("By hand"),
    });
    let manual = org.ok(&app, "POST", "/revisions", Some(body)).await;
    assert_eq!(manual["prompt_history"], second["prompt_history"]);

    let page = org.ok(&app, "GET", "/revisions?limit=2", None).await;
    assert_eq!(page["items"][0]["id"], manual["id"]);
    assert_eq!(page["items"][0]["prompt"], Value::Null);
    assert_eq!(page["items"][1]["prompt"], "Move the board up");
    assert!(page["items"][0].get("document").is_none());
    let cursor = page["next_cursor"].as_str().unwrap();
    let rest = org
        .ok(&app, "GET", &format!("/revisions?cursor={cursor}"), None)
        .await;
    assert_eq!(rest["items"][0]["id"], first["id"]);
    assert_eq!(rest["next_cursor"], Value::Null);

    let rows = org.audit_rows(&app, "career_site.ai_generated").await;
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|row| row.contains("\"success\"") && !row.contains("canary"))
    );
}

#[tokio::test]
async fn a_saved_version_1_document_is_stored_as_version_2_with_todays_look() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let saved = org.save(&app, "Join us").await;
    assert_eq!(saved["document"]["version"], 2, "{saved}");
    let theme = &saved["document"]["theme"];
    assert_eq!(theme["archetype"], "editorial_minimal");
    assert_eq!(theme["surface_style"], "bordered");
    assert_eq!(theme["hero_variant"], "editorial_centered");
}

#[tokio::test]
async fn publishing_and_rolling_back_change_the_public_site() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let a = org.save(&app, "Version A").await;
    let b = org.save(&app, "Version B").await;

    let no_slug = org.publish(&app, &a, &Value::Null).await;
    assert_eq!(no_slug.status, 409, "{}", no_slug.text);
    assert!(
        no_slug.json()["type"]
            .as_str()
            .unwrap()
            .ends_with("career-site-conflict")
    );
    assert_eq!(org.slug(&app, "jobs").await.status, 422);
    let settings = org.slug(&app, "careers").await;
    assert_eq!(settings.status, 200, "{}", settings.text);
    assert!(
        settings.json()["public_url"]
            .as_str()
            .unwrap()
            .ends_with("/careers/acme/careers")
    );
    assert_eq!(org.public(&app, "careers").await.status, 404);

    assert_eq!(org.publish(&app, &a, &Value::Null).await.status, 200);
    let stale = org.publish(&app, &b, &Value::Null).await;
    assert_eq!(stale.status, 409, "{}", stale.text);
    assert_eq!(stale.json()["current_published_revision_id"], a["id"]);
    assert_eq!(org.publish(&app, &b, &a["id"]).await.status, 200);
    assert_eq!(org.publish(&app, &a, &b["id"]).await.status, 200);

    let public = org.public(&app, "careers").await;
    assert_eq!(public.status, 200, "{}", public.text);
    let body = public.json();
    assert_eq!(body["blocks"][0]["headline"], "Version A");
    assert!(body.get("prompt_history").is_none() && body.get("created_by").is_none());
    let read = |revision: &Value| format!("/revisions/{}", revision["id"].as_str().unwrap());
    assert_eq!(
        org.ok(&app, "GET", &read(&a), None).await["status"],
        "published"
    );
    assert_eq!(
        org.ok(&app, "GET", &read(&b), None).await["status"],
        "archived"
    );

    // The slug is fixed now; setting it to itself changes nothing.
    assert_eq!(org.slug(&app, "careers").await.status, 200);
    assert_eq!(org.slug(&app, "other").await.status, 409);

    let list = common::get(&app.router, "/v1/public/organizations/acme/career-sites").await;
    assert_eq!(list.json()["items"][0]["career_site_slug"], "careers");
    assert_eq!(org.audit_rows(&app, "career_site.published").await.len(), 3);
}

#[tokio::test]
async fn two_publishes_with_one_expectation_yield_one_conflict() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let a = org.save(&app, "Version A").await;
    let b = org.save(&app, "Version B").await;
    assert_eq!(org.slug(&app, "careers").await.status, 200);

    let (first, second) = tokio::join!(
        org.publish(&app, &a, &Value::Null),
        org.publish(&app, &b, &Value::Null),
    );
    let mut statuses = [first.status.as_u16(), second.status.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 409], "{} {}", first.text, second.text);
}

#[tokio::test]
async fn every_public_miss_is_the_same_answer() {
    let app = AuthApp::new().await;
    let a = org(&app, "org-a").await;
    let b = org(&app, "org-b").await;
    assert_eq!(a.slug(&app, "draft-only").await.status, 200);
    a.save(&app, "Draft").await;
    assert_eq!(b.slug(&app, "theirs").await.status, 200);
    let theirs = b.save(&app, "Theirs").await;
    assert_eq!(b.publish(&app, &theirs, &Value::Null).await.status, 200);

    let mut answers = Vec::new();
    for uri in [
        "/v1/public/organizations/nobody/career-sites/theirs",
        "/v1/public/organizations/org-a/career-sites/unknown",
        "/v1/public/organizations/org-a/career-sites/draft-only",
        "/v1/public/organizations/org-a/career-sites/theirs",
        "/v1/public/organizations/org-a/career-sites",
        "/v1/public/organizations/org-b/career-sites/%00",
        "/v1/public/organizations/org-b/jobs?career_site=%00",
    ] {
        let response = common::get(&app.router, uri).await;
        assert_eq!(response.status, 404, "{uri}");
        let mut body = response.json();
        body.as_object_mut().unwrap().remove("trace_id");
        let mut headers: Vec<_> = response
            .headers
            .iter()
            .filter(|(name, _)| !matches!(name.as_str(), "date" | "x-request-id"))
            .map(|(name, value)| format!("{name}: {value:?}"))
            .collect();
        headers.sort();
        answers.push((body, headers));
    }
    assert!(
        answers.windows(2).all(|pair| pair[0] == pair[1]),
        "{answers:#?}"
    );
}

#[tokio::test]
async fn only_a_user_with_career_site_manage_may_touch_the_site() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let other = org(&app, "other").await;
    let revision = acme.save(&app, "Ours").await;
    let session = async |role: BusinessUnitRole, name: &str| {
        let user = testing::insert_user(&app.pool, acme.id, name, OrgRole::Member, None).await;
        testing::insert_membership(&app.pool, acme.id, user, acme.unit, role).await;
        common::session_for(&app.pool, acme.id, user).await
    };
    let recruiter = session(BusinessUnitRole::Recruiter, "r@acme.example.com").await;
    let manager = session(BusinessUnitRole::HiringManager, "h@acme.example.com").await;

    let root = acme.root();
    assert_eq!(
        call(&app.router, "GET", &root, &recruiter, None)
            .await
            .status,
        200
    );
    assert_eq!(
        call(&app.router, "GET", &root, &manager, None).await.status,
        403
    );

    // Another organization's unit and revision do not exist.
    assert_eq!(
        call(&app.router, "GET", &root, &other.owner, None)
            .await
            .status,
        404
    );
    let id = revision["id"].as_str().unwrap();
    let path = format!("{}/revisions/{id}", other.root());
    assert_eq!(
        call(&app.router, "GET", &path, &other.owner, None)
            .await
            .status,
        404
    );
    let publish = format!("{path}/publish");
    let body = json!({ "expected_published_revision_id": null });
    assert_eq!(
        call(&app.router, "POST", &publish, &other.owner, Some(body))
            .await
            .status,
        404
    );
    let body = json!({ "language": "en-US", "parent_revision_id": id, "document": document("x") });
    let save = format!("{}/revisions", other.root());
    assert_eq!(
        call(&app.router, "POST", &save, &other.owner, Some(body))
            .await
            .status,
        404
    );
}

fn job_content(title: &str, department: &str) -> Value {
    json!({
        "title": title,
        "department": department,
        "description": "Build the product.",
        "contract_type": "full_time",
        "location_subdivision_code": "US-TX",
        "location_city": "Austin",
        "salary_min_cents": 9_000_000,
        "salary_max_cents": 12_000_000,
        "salary_period": "year",
        "requirements_json": { "criteria": [
            { "name": "Craft", "description": "Shipped work.", "weight": 100, "must_have": true },
        ] },
        "scorecard_template": { "attributes": [ { "name": "Craft", "description": "Care." } ] },
    })
}

#[tokio::test]
async fn the_open_roles_board_filters_the_units_open_jobs_by_country_and_department() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let jobs = format!("/v1/business-units/{}/jobs", org.unit);
    let post = async |uri: String, body: Option<Value>| {
        let response = call(&app.router, "POST", &uri, &org.owner, body).await;
        assert!(response.status.is_success(), "{uri}: {}", response.text);
        response.json()
    };
    for (title, department) in [("Designer", " Design "), ("Engineer", "Engineering")] {
        let content = job_content(title, department);
        let job = post(jobs.clone(), Some(content)).await;
        assert_eq!(job["department"], department.trim());
        let id = job["id"].as_str().unwrap().to_owned();
        let pending = post(format!("{jobs}/{id}/submit"), None).await;
        let approval = json!({ "approval_id": pending["pending_approval"]["id"] });
        post(format!("{jobs}/{id}/approve"), Some(approval)).await;
    }

    let public = "/v1/public/organizations/acme/jobs";
    let list = async |query: &str| common::get(&app.router, &format!("{public}{query}")).await;
    // Before the site is published, a job names no site and no site filter finds one.
    assert_eq!(org.slug(&app, "careers").await.status, 200);
    let before = list("").await.json();
    assert_eq!(before["items"][0]["career_site_slug"], Value::Null);
    assert!(before.get("facets").is_none());
    assert_eq!(list("?career_site=careers").await.status, 404);

    let revision = org.save(&app, "Join us").await;
    assert_eq!(org.publish(&app, &revision, &Value::Null).await.status, 200);

    let all = list("?career_site=careers").await.json();
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    assert_eq!(all["items"][0]["career_site_slug"], "careers");
    assert_eq!(all["facets"]["countries"], json!(["US"]));
    assert_eq!(
        all["facets"]["departments"],
        json!(["Design", "Engineering"])
    );

    let design = list("?career_site=careers&department=Design&country_code=US")
        .await
        .json();
    assert_eq!(design["items"].as_array().unwrap().len(), 1);
    assert_eq!(design["items"][0]["title"], "Designer");
    assert_eq!(design["items"][0]["department"], "Design");
    assert_eq!(design["facets"], all["facets"]);

    for filter in ["country_code=%00", "department=%00"] {
        let refused = list(&format!("?career_site=careers&{filter}")).await;
        assert_eq!(refused.status, 400, "{filter}: {}", refused.text);
    }

    // Neither a draft of this unit nor another unit's open job reaches the board or its facets.
    let other = json!({ "name": "Other", "country_code": "US" });
    let other_unit = post("/v1/business-units".to_owned(), Some(other)).await;
    let other_unit = other_unit["id"].as_str().unwrap().to_owned();
    let content = |title: &str, department: &str| {
        let mut content = job_content(title, department);
        content["location_subdivision_code"] = "US-NY".into();
        content
    };
    post(jobs.clone(), Some(job_content("Draft", "Secret"))).await;
    let elsewhere = format!("/v1/business-units/{other_unit}/jobs");
    let job = post(elsewhere.clone(), Some(content("Elsewhere", "Legal"))).await;
    let id = job["id"].as_str().unwrap().to_owned();
    let pending = post(format!("{elsewhere}/{id}/submit"), None).await;
    let approval = json!({ "approval_id": pending["pending_approval"]["id"] });
    post(format!("{elsewhere}/{id}/approve"), Some(approval)).await;
    let scoped = list("?career_site=careers").await.json();
    assert_eq!(scoped["items"].as_array().unwrap().len(), 2);
    assert_eq!(scoped["facets"], all["facets"]);

    let none = list("?career_site=careers&country_code=BR").await;
    assert_eq!(none.status, 200, "{}", none.text);
    assert_eq!(none.json()["items"], json!([]));
    assert_eq!(list("?career_site=unknown").await.status, 404);
}

#[tokio::test]
async fn a_model_answer_with_a_logo_url_stores_the_parents_logo_or_none() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let (router, fake) = scripted_router(&app);
    let uri = format!("{}/revisions/generate", org.root());
    let mut repaired = document("Join us");
    repaired["theme"]
        .as_object_mut()
        .unwrap()
        .remove("logo_url");
    // The generation schema requires what a saved document may omit.
    for (member, value) in [
        ("archetype", "ai_native"),
        ("surface_style", "flat"),
        ("corner_radius", "sharp"),
        ("density", "airy"),
        ("hero_variant", "manifesto"),
    ] {
        repaired["theme"][member] = value.into();
    }
    let mut with_logo = repaired.clone();
    with_logo["theme"]["logo_url"] = "https://model.example.com/logo.png".into();
    let generate = async |parent: Value| {
        // The strict schema refuses the first answer, so the repair attempt runs.
        fake.script(FakeStep::Respond(with_logo.to_string()));
        fake.script(FakeStep::Respond(repaired.to_string()));
        let mut body = json!({ "language": "en-US", "prompt": "A site" });
        if !parent.is_null() {
            body["parent_revision_id"] = parent;
        }
        let response = call(&router, "POST", &uri, &org.owner, Some(body)).await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()
    };

    let without_parent = generate(Value::Null).await;
    assert_eq!(without_parent["document"]["theme"]["logo_url"], Value::Null);

    let mut ours = document("By hand");
    ours["theme"]["logo_url"] = "https://cdn.example.com/logo.png".into();
    let body = json!({ "language": "en-US", "document": ours });
    let parent = org.ok(&app, "POST", "/revisions", Some(body)).await;
    let refined = generate(parent["id"].clone()).await;
    assert_eq!(
        refined["document"]["theme"]["logo_url"],
        "https://cdn.example.com/logo.png"
    );
}

/// A router whose provider answers what the test scripts.
fn scripted_router(app: &AuthApp) -> (axum::Router, Arc<FakeProvider>) {
    router_with_settings(app, GatewaySettings::default())
}

fn router_with_settings(
    app: &AuthApp,
    settings: GatewaySettings,
) -> (axum::Router, Arc<FakeProvider>) {
    let fake = Arc::new(FakeProvider::new());
    let gateway = LlmGateway::new(
        settings,
        Arc::new(StaticCredentialResolver::new(ProviderConfig {
            endpoint_source: EndpointSource::Operator,
            provider: ProviderKind::Fake,
            base_url: None,
            model: "fake-model".to_owned(),
            api_key: Secret::default(),
            embedding_model: None,
            account_generation: None,
        })),
        Arc::new(PgUsageStore::new(app.pool.clone())),
        app.clock.clone() as Arc<dyn Clock>,
    )
    .with_provider(fake.clone());
    (app.router_with_gateway(gateway), fake)
}

#[tokio::test]
async fn a_failed_generation_stores_nothing_and_audits_without_the_prompt() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let (router, fake) = scripted_router(&app);
    let uri = format!("{}/revisions/generate", org.root());
    let generate = async || {
        let body = json!({ "language": "en-US", "prompt": "canary-9b1c" });
        call(&router, "POST", &uri, &org.owner, Some(body)).await
    };

    // A NUL is refused before the provider is called.
    let body = json!({ "language": "en-US", "prompt": "canary\u{0}" });
    let refused = call(&router, "POST", &uri, &org.owner, Some(body)).await;
    assert_eq!(refused.status, 422, "{}", refused.text);
    assert_eq!(refused.json()["errors"][0]["pointer"], "/prompt");
    assert_eq!(fake.requests().len(), 0);

    // Not JSON, twice: the answer and its one repair.
    fake.script(FakeStep::Respond("not a document".to_owned()));
    fake.script(FakeStep::Respond("not a document".to_owned()));
    assert_eq!(generate().await.status, 502);
    // Valid for the schema, refused by the document rules (spec §6.3).
    let mut markup = document("<script>");
    markup["theme"].as_object_mut().unwrap().remove("logo_url");
    fake.script(FakeStep::Respond(markup.to_string()));
    assert_eq!(generate().await.status, 502);
    fake.script(FakeStep::Fail(LlmError::ProviderUnavailable));
    fake.script(FakeStep::Fail(LlmError::ProviderUnavailable));
    fake.script(FakeStep::Fail(LlmError::ProviderUnavailable));
    let unavailable = generate().await;
    assert!(unavailable.status.is_server_error(), "{}", unavailable.text);

    let page = org.ok(&app, "GET", "/revisions", None).await;
    assert_eq!(page["items"], json!([]));
    let rows = org.audit_rows(&app, "career_site.ai_generated").await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(
        rows.iter()
            .all(|row| !row.contains("canary") && !row.contains("\"success\""))
    );
}

#[tokio::test]
async fn a_generation_over_the_limit_writes_nothing_and_shares_the_counter_of_job_drafts() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let jobs = format!("/v1/business-units/{}/jobs", org.unit);
    let content = job_content("Engineer", "Engineering");
    let job = call(&app.router, "POST", &jobs, &org.owner, Some(content)).await;
    assert_eq!(job.status, 201, "{}", job.text);
    let architect = format!("{jobs}/{}/architect", job.json()["id"].as_str().unwrap());
    let settings = GatewaySettings {
        rate_per_minute: 1,
        ..GatewaySettings::default()
    };
    let (router, fake) = router_with_settings(&app, settings);
    let uri = format!("{}/revisions/generate", org.root());
    let generate = async || {
        let body = json!({ "language": "en-US", "prompt": "A warm site" });
        call(&router, "POST", &uri, &org.owner, Some(body)).await
    };
    let written = async || {
        let mut tx = app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(org.id.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query_as::<_, (i64, i64, i64)>(
            "SELECT (SELECT count(*) FROM llm_usage_records),
                    (SELECT count(*) FROM audit_logs),
                    (SELECT count(*) FROM career_site_revisions)",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap()
    };

    fake.script(FakeStep::Fail(LlmError::ProviderUnavailable));
    fake.script(FakeStep::Fail(LlmError::ProviderUnavailable));
    fake.script(FakeStep::Fail(LlmError::ProviderUnavailable));
    let before = written().await;
    let failed = generate().await;
    assert!(failed.status.is_server_error(), "{}", failed.text);
    // An admitted call that the provider failed is still recorded.
    let admitted = written().await;
    assert_eq!(
        (admitted.0, admitted.1, admitted.2),
        (before.0 + 1, before.1 + 1, before.2)
    );
    let calls = fake.requests().len();

    let refused = generate().await;
    assert_eq!(refused.status, 429, "{}", refused.text);
    assert!(refused.headers.contains_key("retry-after"));
    let draft = json!({ "brief": "brief" });
    let drafted = call(&router, "POST", &architect, &org.owner, Some(draft)).await;
    assert_eq!(drafted.status, 429, "{}", drafted.text);
    assert_eq!(written().await, admitted);
    assert_eq!(fake.requests().len(), calls);
}

#[tokio::test]
async fn a_job_posting_names_the_logo_of_the_published_site_and_the_public_page() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let jobs = format!("/v1/business-units/{}/jobs", org.unit);
    let post = async |uri: String, body: Option<Value>| {
        let response = call(&app.router, "POST", &uri, &org.owner, body).await;
        assert!(response.status.is_success(), "{uri}: {}", response.text);
        response.json()
    };
    let job = post(jobs.clone(), Some(job_content("Designer", "Design"))).await;
    let id = job["id"].as_str().unwrap().to_owned();
    let pending = post(format!("{jobs}/{id}/submit"), None).await;
    let approval = json!({ "approval_id": pending["pending_approval"]["id"] });
    post(format!("{jobs}/{id}/approve"), Some(approval)).await;

    let page = format!("/v1/public/organizations/acme/jobs/{id}");
    let read = async || {
        let response = common::get(&app.router, &page).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()["posting_json_ld"].clone()
    };
    let logo = "https://cdn.example.com/logo.png";
    let mut with_logo = document("Join us");
    with_logo["theme"]["logo_url"] = logo.into();
    assert_eq!(org.slug(&app, "careers").await.status, 200);
    let body = json!({ "language": "en-US", "document": with_logo });
    let revision = org.ok(&app, "POST", "/revisions", Some(body)).await;

    // A draft's logo is not public.
    let posting = read().await;
    assert_eq!(posting["@type"], "JobPosting");
    assert_eq!(posting["title"], "Designer");
    assert_eq!(
        posting["url"],
        format!("{}/careers/acme/jobs/{id}", common::ORIGIN)
    );
    assert!(posting["hiringOrganization"].get("logo").is_none());

    assert_eq!(org.publish(&app, &revision, &Value::Null).await.status, 200);
    let posting = read().await;
    assert_eq!(posting["hiringOrganization"]["logo"], logo);

    // The posting and the feed end with the job's requirements; the feed escapes that HTML.
    let body = "<p>Build the product.</p><h2>Requirements</h2><ul>\
                <li><strong>Craft</strong> (Must have)<br>Shipped work.</li></ul>";
    assert_eq!(posting["description"], body);
    let feed = common::get(&app.router, "/v1/public/organizations/acme/feeds/jobs.xml").await;
    assert_eq!(feed.status, 200, "{}", feed.text);
    let escaped = body.replace('<', "&lt;").replace('>', "&gt;");
    assert!(
        feed.text
            .contains(&format!("<description>{escaped}</description>")),
        "{}",
        feed.text
    );
}

#[tokio::test]
async fn the_inspiration_catalogue_is_for_those_who_manage_career_sites() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let get = |query: &str| {
        let uri = format!("/v1/career-site/inspirations{query}");
        let router = app.router.clone();
        let owner = org.owner.clone();
        async move { call(&router, "GET", &uri, &owner, None).await }
    };

    let english = get("?vertical=healthcare").await;
    assert_eq!(english.status, 200, "{}", english.text);
    let items = english.json()["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 3);
    let first = &items[0];
    assert_eq!(first["id"], "healthcare.modern_enterprise");
    assert_eq!(first["name"], "Enterprise");
    assert_eq!(first["reference_brands"], json!(["Oscar Health"]));
    assert_eq!(first["default_theme"]["archetype"], first["archetype"]);
    assert_eq!(first["skeleton_blocks"][0]["type"], "hero");
    assert!(first["palette"]["primary"].is_string());

    let portuguese = get("?vertical=healthcare&language=pt-BR").await.json();
    assert_ne!(
        portuguese["items"][0]["skeleton_blocks"],
        first["skeleton_blocks"]
    );

    for query in ["", "?vertical=mining", "?vertical=other&language=fr-FR"] {
        assert_eq!(get(query).await.status, 400, "{query}");
    }

    let outsider = testing::insert_user(
        &app.pool,
        org.id,
        "nobody@acme.example.com",
        OrgRole::Member,
        None,
    )
    .await;
    let outsider = common::session_for(&app.pool, org.id, outsider).await;
    let uri = "/v1/career-site/inspirations?vertical=other";
    let refused = call(&app.router, "GET", uri, &outsider, None).await;
    assert_eq!(refused.status, 403, "{}", refused.text);
}

#[tokio::test]
async fn generation_takes_a_preset_of_the_catalogue_only() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let mut body = json!({
        "language": "en-US",
        "prompt": "A calm page",
        "inspiration_preset_id": "healthcare.b2b_transparent",
    });
    org.ok(&app, "POST", "/revisions/generate", Some(body.clone()))
        .await;
    // Every tenant query of the brief carries its organization filter (REL-01).
    let ran = testing::recorded_queries();
    for query in career_site_brief::QUERIES {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
    }

    body["inspiration_preset_id"] = "healthcare.unknown".into();
    let response = org
        .send(&app, "POST", "/revisions/generate", Some(body))
        .await;
    assert_eq!(response.status, 422, "{}", response.text);
    assert_eq!(
        response.json()["errors"][0]["code"],
        "career_site.unknown_preset"
    );
}

#[tokio::test]
async fn the_model_is_told_of_the_unit_and_of_its_open_jobs_only() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let post = async |uri: String, body: Option<Value>| {
        let response = call(&app.router, "POST", &uri, &org.owner, body).await;
        assert!(response.status.is_success(), "{uri}: {}", response.text);
        response.json()
    };
    let unit = format!("/v1/business-units/{}", org.unit);
    let fields = json!({
        "industry_vertical": "healthcare",
        "company_summary": "summary-marker",
        "branding_config": { "accent_color": "#1A2B3C" },
    });
    let patched = call(&app.router, "PATCH", &unit, &org.owner, Some(fields)).await;
    assert_eq!(patched.status, 200, "{}", patched.text);
    let other = json!({ "name": "Other", "country_code": "US" });
    let other = post("/v1/business-units".to_owned(), Some(other)).await;

    let create = async |unit: String, department: &str, city: &str, workplace: &str| {
        let jobs = format!("/v1/business-units/{unit}/jobs");
        let mut content = job_content("Engineer", department);
        content["location_city"] = city.into();
        content["workplace_type"] = workplace.into();
        let job = post(jobs.clone(), Some(content)).await;
        format!("{jobs}/{}", job["id"].as_str().unwrap())
    };
    let open = async |job: String| {
        let pending = post(format!("{job}/submit"), None).await;
        let approval = json!({ "approval_id": pending["pending_approval"]["id"] });
        post(format!("{job}/approve"), Some(approval)).await;
    };
    for n in 0..12 {
        let (department, city) = (format!("dept-{n:02}"), format!("city-{n:02}"));
        open(create(org.unit.to_string(), &department, &city, "onsite").await).await;
    }
    // Both sort first, so a lost filter would put them among the values the model is told.
    create(
        org.unit.to_string(),
        "aaa-draft-dept",
        "aaa-draft-city",
        "remote",
    )
    .await;
    let elsewhere = other["id"].as_str().unwrap().to_owned();
    open(create(elsewhere, "aaa-other-dept", "aaa-other-city", "hybrid").await).await;

    let (router, fake) = scripted_router(&app);
    fake.script(FakeStep::Respond(
        include_str!("../../ats-core/src/career_site/fixtures/generate.en-US.json").to_owned(),
    ));
    let body = json!({
        "language": "en-US",
        "prompt": "prompt-marker",
        "inspiration_preset_id": "healthcare.b2b_transparent",
    });
    let uri = format!("{}/revisions/generate", org.root());
    let response = call(&router, "POST", &uri, &org.owner, Some(body)).await;
    assert_eq!(response.status, 201, "{}", response.text);

    let requests = fake.requests();
    assert_eq!(requests.len(), 1);
    let (instructions, content) = (&requests[0].instructions, &requests[0].content);
    for value in ["prompt-marker", "summary-marker", "#1A2B3C", "onsite"] {
        assert!(content.contains(value), "{value}: {content}");
    }
    for prefix in ["dept-", "city-"] {
        assert_eq!(content.matches(prefix).count(), 10, "{prefix}: {content}");
    }
    for absent in ["aaa-draft", "aaa-other", "remote\"", "hybrid\""] {
        assert!(!content.contains(absent), "{absent}: {content}");
    }
    assert!(instructions.contains("Industry vertical: healthcare\n"));
    assert!(instructions.contains("\"archetype\":\"b2b_transparent\""));
}
