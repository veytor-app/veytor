//! ATS-024 S7 (Career Builder v2 spec §8.3, §9; ADR 0025): `robots.txt`, the sitemaps and the
//! llms files.
//!
//! - The root files list exactly the organizations with an open job or a published site.
//! - The files of an organization list its open jobs and published sites, never a draft, a
//!   closed job or another organization's job; with nothing public they are not there.

mod common;

use ats_core::auth::OrgRole;
use ats_core::ids::BusinessUnitId;
use ats_core::repo::job_discovery;
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, ORIGIN, TestResponse, call};

struct Org {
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
    let owner = common::session_for(&app.pool, id, owner_id).await;
    Org { unit, owner }
}

impl Org {
    async fn call(&self, app: &AuthApp, method: &str, uri: &str, body: Option<Value>) -> Value {
        let response = call(&app.router, method, uri, &self.owner, body).await;
        assert!(response.status.is_success(), "{uri}: {}", response.text);
        response.json()
    }

    async fn draft(&self, app: &AuthApp, title: &str) -> Value {
        let uri = format!("/v1/business-units/{}/jobs", self.unit);
        let content = json!({
            "title": title,
            "description": "Build the services.\n\n- Rust",
            "contract_type": "full_time",
            "location_subdivision_code": "US-TX",
            "location_city": "Austin",
            "scorecard_template": { "attributes": [
                { "name": "Systems thinking", "description": "Designs for failure." }
            ] },
            "requirements_json": { "criteria": [
                { "name": "Rust", "description": "Production services.", "weight": 100,
                  "must_have": true },
            ] },
        });
        self.call(app, "POST", &uri, Some(content)).await
    }

    async fn transition(
        &self,
        app: &AuthApp,
        job: &Value,
        operation: &str,
        body: Option<Value>,
    ) -> Value {
        let id = job["id"].as_str().unwrap();
        let uri = format!("/v1/business-units/{}/jobs/{id}/{operation}", self.unit);
        self.call(app, "POST", &uri, body).await
    }

    async fn open(&self, app: &AuthApp, title: &str) -> String {
        let job = self.draft(app, title).await;
        let pending = self.transition(app, &job, "submit", None).await;
        let approval = pending["pending_approval"]["id"].clone();
        let body = Some(json!({ "approval_id": approval }));
        let open = self.transition(app, &pending, "approve", body).await;
        open["id"].as_str().unwrap().to_owned()
    }
}

async fn fetch(app: &AuthApp, uri: &str) -> TestResponse {
    common::get(&app.router, uri).await
}

async fn text(app: &AuthApp, uri: &str, content_type: &str) -> String {
    let response = fetch(app, uri).await;
    assert_eq!(response.status, 200, "{uri}: {}", response.text);
    assert_eq!(response.headers["content-type"], content_type, "{uri}");
    assert_eq!(
        response.headers["cache-control"], "public, max-age=300",
        "{uri}"
    );
    response.text
}

const XML: &str = "application/xml; charset=utf-8";
const MARKDOWN: &str = "text/markdown; charset=utf-8";

#[tokio::test]
async fn robots_txt_names_the_sitemap() {
    let app = AuthApp::new().await;
    let robots = text(&app, "/robots.txt", "text/plain; charset=utf-8").await;
    for rule in ["/careers/*/jobs/*/apply", "/careers/*/*/talent-pool"] {
        assert!(robots.contains(&format!("Disallow: {rule}\n")), "{robots}");
    }
    assert!(robots.contains(&format!("Sitemap: {ORIGIN}/sitemap.xml\n")));
}

#[tokio::test]
async fn the_root_files_list_only_organizations_with_something_public() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let quiet = org(&app, "quiet").await;
    acme.open(&app, "Engineer").await;
    quiet.draft(&app, "Draft job").await;

    for (uri, content_type, file) in [
        ("/sitemap.xml", XML, "sitemap.xml"),
        ("/llms.txt", MARKDOWN, "llms.txt"),
        ("/llms-full.txt", MARKDOWN, "llms-full.txt"),
    ] {
        let body = text(&app, uri, content_type).await;
        assert!(
            body.contains(&format!("{ORIGIN}/careers/acme/{file}")),
            "{body}"
        );
        assert!(!body.contains("quiet"), "{body}");
    }
}

#[tokio::test]
async fn the_files_of_an_organization_list_its_open_jobs_only() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let globex = org(&app, "globex").await;
    let open = acme.open(&app, "Open job").await;
    let draft = acme.draft(&app, "Draft job").await;
    let closed = acme.open(&app, "Closed job").await;
    acme.transition(&app, &json!({ "id": closed }), "close", None)
        .await;
    let foreign = globex.open(&app, "Foreign job").await;

    let url = format!("{ORIGIN}/careers/acme/jobs/{open}");
    let sitemap = text(&app, "/careers/acme/sitemap.xml", XML).await;
    let llms = text(&app, "/careers/acme/llms.txt", MARKDOWN).await;
    let full = text(&app, "/careers/acme/llms-full.txt", MARKDOWN).await;
    assert!(sitemap.contains(&format!("<loc>{url}</loc>")), "{sitemap}");
    assert!(llms.contains(&format!("[Open job]({url})")), "{llms}");
    assert!(llms.contains(&format!("({url}.md)")), "{llms}");
    for line in [
        "## Open job",
        "Build the services.",
        "- Rust (Must have): Production services.",
    ] {
        assert!(full.contains(line), "{line}: {full}");
    }
    // Every tenant query of the files carries its organization filter (REL-01).
    let ran = testing::recorded_queries();
    for query in job_discovery::QUERIES {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
    }
    let draft = draft["id"].as_str().unwrap();
    for body in [&sitemap, &llms, &full] {
        for hidden in [
            draft,
            &closed,
            &foreign,
            "Draft job",
            "Closed job",
            "Foreign job",
        ] {
            assert!(!body.contains(hidden), "{hidden}: {body}");
        }
    }
}

#[tokio::test]
async fn an_organization_with_nothing_public_has_no_files() {
    let app = AuthApp::new().await;
    let quiet = org(&app, "quiet").await;
    quiet.draft(&app, "Draft job").await;

    let unknown = fetch(&app, "/careers/nobody/llms.txt").await;
    assert_eq!(unknown.status, 404);
    for file in ["sitemap.xml", "llms.txt", "llms-full.txt"] {
        let response = fetch(&app, &format!("/careers/quiet/{file}")).await;
        assert_eq!(response.status, 404, "{file}");
        assert_eq!(response.text, unknown.text, "{file}");
    }
}

#[tokio::test]
async fn a_published_site_without_jobs_is_listed() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let site = format!("/v1/business-units/{}/career-site", acme.unit);
    let document = json!({
        "version": 1,
        "theme": { "theme_mode": "light", "brand_primary_color": "#1F6FEB",
                   "font_pair": "veytor", "logo_url": null },
        "blocks": [
            { "type": "hero", "headline": "Join us", "subheadline": "", "cta_label": "Roles" },
            { "type": "open_roles_board", "title": "Open roles",
              "filters": { "country": true, "department": true } },
        ],
    });
    let body = json!({ "language": "en-US", "document": document });
    let revision = acme
        .call(&app, "POST", &format!("{site}/revisions"), Some(body))
        .await;
    let slug = json!({ "career_site_slug": "cloud" });
    acme.call(&app, "PATCH", &site, Some(slug)).await;
    let id = revision["id"].as_str().unwrap();
    let body = json!({ "expected_published_revision_id": null });
    acme.call(
        &app,
        "POST",
        &format!("{site}/revisions/{id}/publish"),
        Some(body),
    )
    .await;

    let url = format!("{ORIGIN}/careers/acme/cloud");
    let index = text(&app, "/sitemap.xml", XML).await;
    assert!(index.contains("/careers/acme/sitemap.xml"), "{index}");
    let sitemap = text(&app, "/careers/acme/sitemap.xml", XML).await;
    assert!(sitemap.contains(&format!("<loc>{url}</loc>")), "{sitemap}");
    let llms = text(&app, "/careers/acme/llms.txt", MARKDOWN).await;
    assert!(llms.contains(&format!("]({url})")), "{llms}");
}

/// The status, content type and body of a job's address, asked with `accept`.
async fn job_address(app: &AuthApp, uri: &str, accept: &str) -> TestResponse {
    let request = axum::http::Request::get(uri)
        .header("accept", accept)
        .body(axum::body::Body::empty())
        .unwrap();
    let response = common::send(&app.router, request).await;
    let vary: Vec<_> = response.headers.get_all("vary").iter().collect();
    assert!(
        vary.iter().any(|value| *value == "accept"),
        "{uri}: {vary:?}"
    );
    response
}

#[tokio::test]
async fn a_job_has_a_markdown_page_under_both_addresses() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let open = acme.open(&app, "Open job").await;
    let closed = acme.open(&app, "Closed job").await;
    acme.transition(&app, &json!({ "id": closed }), "close", None)
        .await;
    let draft = acme.draft(&app, "Draft job").await;
    let draft = draft["id"].as_str().unwrap();

    let uri = format!("/careers/acme/jobs/{open}");
    let by_name = job_address(&app, &format!("{uri}.md"), "*/*").await;
    assert_eq!(by_name.status, 200, "{}", by_name.text);
    assert_eq!(by_name.headers["content-type"], MARKDOWN);
    assert_eq!(by_name.headers["cache-control"], "no-cache");
    assert!(
        by_name.text.starts_with("---\ntitle: \"Open job\"\n"),
        "{}",
        by_name.text
    );
    let asked = job_address(&app, &uri, "text/markdown, */*;q=0.1").await;
    assert_eq!(asked.text, by_name.text);
    let browser = job_address(&app, &uri, "text/html,*/*;q=0.8").await;
    assert_eq!(browser.headers["content-type"], "text/html; charset=utf-8");
    let preferred = job_address(&app, &uri, "text/html, text/markdown;q=0.5").await;
    assert_eq!(preferred.text, browser.text);

    let gone = job_address(&app, &format!("/careers/acme/jobs/{closed}.md"), "*/*").await;
    assert_eq!(gone.status, 410, "{}", gone.text);
    assert_eq!(gone.headers["content-type"], MARKDOWN);
    assert!(!gone.text.contains("Closed job"), "{}", gone.text);
    assert!(gone.text.contains("/careers/acme)"), "{}", gone.text);

    let html = job_address(&app, &format!("/careers/acme/jobs/{draft}"), "*/*").await;
    for hidden in [
        format!("/careers/acme/jobs/{draft}.md"),
        "/careers/acme/jobs/not-a-job.md".to_owned(),
        format!("/careers/nobody/jobs/{open}.md"),
    ] {
        let response = job_address(&app, &hidden, "*/*").await;
        assert_eq!(response.status, 404, "{hidden}");
        assert_eq!(response.text, html.text, "{hidden}");
    }
}

#[tokio::test]
async fn a_job_past_valid_through_leaves_the_sitemap_only() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let current = acme.open(&app, "Current job").await;
    let passed = acme.open(&app, "Passed job").await;
    for (id, until) in [
        (&current, "2999-01-01T00:00:00Z"),
        (&passed, "2020-01-01T00:00:00Z"),
    ] {
        let uri = format!("/v1/business-units/{}/jobs/{id}/valid-through", acme.unit);
        let body = Some(json!({ "valid_through": until }));
        acme.call(&app, "PUT", &uri, body).await;
    }

    let sitemap = text(&app, "/careers/acme/sitemap.xml", XML).await;
    assert!(sitemap.contains(&current), "{sitemap}");
    assert!(!sitemap.contains(&passed), "{sitemap}");
    for file in ["llms.txt", "llms-full.txt"] {
        let body = text(&app, &format!("/careers/acme/{file}"), MARKDOWN).await;
        assert!(body.contains("Passed job"), "{file}: {body}");
    }
    let page = job_address(&app, &format!("/careers/acme/jobs/{passed}.md"), "*/*").await;
    assert_eq!(page.status, 200, "{}", page.text);
}

#[tokio::test]
async fn the_llms_file_describes_the_units_that_have_something_public() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let quiet = org(&app, "quiet").await;
    for (organization, summary) in [(&acme, "We move parcels."), (&quiet, "Nobody reads this.")] {
        let uri = format!("/v1/business-units/{}", organization.unit);
        let body = json!({
            "industry_vertical": "logistics_supply_chain",
            "company_summary": summary,
        });
        organization.call(&app, "PATCH", &uri, Some(body)).await;
    }
    acme.open(&app, "Engineer").await;
    quiet.open(&app, "Closed later").await;

    // A unit of the same organization with only a draft job.
    let unit = json!({ "name": "Drafts", "country_code": "US" });
    let unit = acme
        .call(&app, "POST", "/v1/business-units", Some(unit))
        .await;
    let drafts = Org {
        unit: BusinessUnitId::from_uuid(unit["id"].as_str().unwrap().parse().unwrap()),
        owner: acme.owner.clone(),
    };
    let body = json!({ "company_summary": "Not open yet." });
    let uri = format!("/v1/business-units/{}", drafts.unit);
    drafts.call(&app, "PATCH", &uri, Some(body)).await;
    drafts.draft(&app, "Draft job").await;

    let llms = text(&app, "/careers/acme/llms.txt", MARKDOWN).await;
    for line in [
        "## Companies",
        "Logistics and supply chain",
        "We move parcels.",
    ] {
        assert!(llms.contains(line), "{line}: {llms}");
    }
    for hidden in ["Nobody reads this.", "Not open yet."] {
        assert!(!llms.contains(hidden), "{hidden}: {llms}");
    }
}
