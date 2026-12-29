//! The HTML of `/careers/` (ADR 0025): the rendered pages, the `410` of a closed job, the one
//! `404`, and the pages of the web app that the API passes through.

mod common;

use std::sync::Arc;

use ats_core::auth::OrgRole;
use ats_core::ids::BusinessUnitId;
use ats_core::public_pages::shell::ShellFile;
use ats_core::testing;
use axum::body::Body;
use axum::http::Request;
use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use common::{AuthApp, ORIGIN, TestResponse, call};

/// A production build's `index.html`.
const SHELL: &str = include_str!("fixtures/web-app-shell.html");

/// An app whose careers pages use the built shell.
async fn app() -> AuthApp {
    let mut app = AuthApp::new().await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("index.html");
    std::fs::write(&path, SHELL).unwrap();
    let shell = Arc::new(ShellFile::load(path).unwrap());
    // The file may go: the loaded copy stays.
    app.configure_scheduling(|state| state.with_careers_shell(shell));
    app
}

struct Org {
    unit: BusinessUnitId,
    owner: String,
}

async fn org(app: &AuthApp, slug: &str) -> Org {
    let (id, unit) = testing::create_organization(&app.pool, slug).await;
    let user = testing::insert_user(
        &app.pool,
        id,
        &format!("owner@{slug}.example.com"),
        OrgRole::Owner,
        None,
    )
    .await;
    let owner = common::session_for(&app.pool, id, user).await;
    Org { unit, owner }
}

impl Org {
    async fn ok(&self, app: &AuthApp, method: &str, path: &str, body: Option<Value>) -> Value {
        app.clock.advance(std::time::Duration::from_secs(1));
        let uri = format!("/v1/business-units/{}{path}", self.unit);
        let response = call(&app.router, method, &uri, &self.owner, body).await;
        assert!(
            response.status.is_success(),
            "{method} {uri}: {}",
            response.text
        );
        if response.text.is_empty() {
            Value::Null
        } else {
            response.json()
        }
    }

    async fn draft(&self, app: &AuthApp, title: &str, city: &str) -> Value {
        let body = json!({
            "title": title,
            "description": "Build and run the services.\n\n- Rust\n- SQL",
            "contract_type": "full_time",
            "location_subdivision_code": "US-TX",
            "location_city": city,
            "salary_min_cents": 9_000_000,
            "salary_max_cents": 12_000_000,
            "salary_period": "year",
            "scorecard_template": { "attributes": [
                { "name": "Systems thinking", "description": "Designs for failure." }
            ] },
            "requirements_json": { "criteria": [
                { "name": "Rust", "description": "Production services.", "weight": 100, "must_have": true },
            ] },
        });
        self.ok(app, "POST", "/jobs", Some(body)).await
    }

    async fn transition(
        &self,
        app: &AuthApp,
        job: &Value,
        operation: &str,
        body: Option<Value>,
    ) -> Value {
        let path = format!("/jobs/{}/{operation}", id(job));
        self.ok(app, "POST", &path, body).await
    }

    async fn pending(&self, app: &AuthApp, title: &str) -> Value {
        let job = self.draft(app, title, "Austin").await;
        self.transition(app, &job, "submit", None).await
    }

    async fn approve(&self, app: &AuthApp, job: &Value) -> Value {
        let approval = json!({ "approval_id": job["pending_approval"]["id"] });
        self.transition(app, job, "approve", Some(approval)).await
    }

    async fn open(&self, app: &AuthApp, title: &str) -> Value {
        let pending = self.pending(app, title).await;
        self.approve(app, &pending).await
    }

    async fn closed(&self, app: &AuthApp, title: &str) -> Value {
        let job = self.open(app, title).await;
        self.transition(app, &job, "close", None).await
    }

    /// Publishes the unit's career site as `/careers/{organization}/{site}`.
    async fn publish_site(&self, app: &AuthApp, site: &str, logo: Option<&str>) {
        self.ok(
            app,
            "PATCH",
            "/career-site",
            Some(json!({ "career_site_slug": site })),
        )
        .await;
        let document = json!({
            "version": 1,
            "theme": {
                "theme_mode": "light",
                "brand_primary_color": "#1F6FEB",
                "font_pair": "veytor",
                "logo_url": logo,
            },
            "blocks": [
                { "type": "hero", "headline": "Join us & grow", "subheadline": "We care for people.",
                  "cta_label": "Roles" },
                { "type": "open_roles_board", "title": "Open roles",
                  "filters": { "country": true, "department": true } },
            ],
        });
        let revision = self
            .ok(
                app,
                "POST",
                "/career-site/revisions",
                Some(json!({ "language": "en-US", "document": document })),
            )
            .await;
        let path = format!("/career-site/revisions/{}/publish", id(&revision));
        self.ok(
            app,
            "POST",
            &path,
            Some(json!({ "expected_published_revision_id": null })),
        )
        .await;
    }
}

fn id(value: &Value) -> String {
    value["id"].as_str().unwrap().to_owned()
}

async fn get(app: &AuthApp, uri: &str) -> TestResponse {
    common::get(&app.router, uri).await
}

fn header<'a>(response: &'a TestResponse, name: &str) -> &'a str {
    response
        .headers
        .get(name)
        .map_or("", |value| value.to_str().unwrap())
}

/// What a `404` may not differ in: the status, the headers but the request ID, and the bytes.
fn shape(response: &TestResponse) -> (u16, Vec<(String, String)>, String) {
    let mut headers: Vec<(String, String)> = response
        .headers
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "date" | "x-request-id"))
        .map(|(name, value)| (name.as_str().to_owned(), value.to_str().unwrap().to_owned()))
        .collect();
    headers.sort();
    (response.status.as_u16(), headers, response.text.clone())
}

fn assert_security_headers(response: &TestResponse) {
    assert_eq!(header(response, "content-type"), "text/html; charset=utf-8");
    assert_eq!(header(response, "x-content-type-options"), "nosniff");
    assert_eq!(
        header(response, "referrer-policy"),
        "strict-origin-when-cross-origin"
    );
    let policy = header(response, "content-security-policy");
    for directive in [
        "default-src 'self';",
        "font-src 'self' data:;",
        "object-src 'none';",
        "frame-ancestors 'self'",
    ] {
        assert!(policy.contains(directive), "{policy}");
    }
}

#[tokio::test]
async fn an_open_job_is_served_with_its_head_content_and_posting() {
    let app = app().await;
    let acme = org(&app, "acme").await;
    let job = acme
        .open(&app, "Nurse </title><script>x</script> & \"co\"")
        .await;
    let address = format!("/careers/acme/jobs/{}", id(&job));

    let page = get(&app, &address).await;

    assert_eq!(page.status, 200, "{}", page.text);
    assert_security_headers(&page);
    assert_eq!(header(&page, "cache-control"), "no-cache");
    assert_eq!(header(&page, "x-robots-tag"), "");
    let title = "Nurse &lt;/title&gt;&lt;script&gt;x&lt;/script&gt; &amp; &quot;co&quot; - acme";
    for part in [
        format!("<title>{title}</title>"),
        format!(r#"<meta property="og:title" content="{title}"/>"#),
        r#"<meta name="description" content="Build and run the services. Rust SQL"/>"#.to_owned(),
        format!(r#"<link rel="canonical" href="{ORIGIN}{address}"/>"#),
        format!(r#"<meta property="og:url" content="{ORIGIN}{address}"/>"#),
        r#"<div id="server-page" lang="en-US">"#.to_owned(),
        r#"<script type="application/ld+json">"#.to_owned(),
        r#""@type":"JobPosting""#.to_owned(),
        "<h2>Requirements</h2>".to_owned(),
        format!(r#"<a href="{address}/apply">Apply</a>"#),
    ] {
        assert!(page.text.contains(&part), "{part} is not in {}", page.text);
    }
    assert!(!page.text.contains("<script>x"));

    // The same bytes for every user agent, and `HEAD` has the headers without the body.
    let bot = common::send(
        &app.router,
        Request::get(&address)
            .header("user-agent", "Googlebot")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(bot.text, page.text);
    let head = common::send(
        &app.router,
        Request::head(&address).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!((head.status.as_u16(), head.text.as_str()), (200, ""));
}

/// Career builder v2 §8.1: a passed date takes the job out of the search engines, and its page
/// stays up.
#[tokio::test]
async fn a_job_past_its_valid_through_is_served_without_a_posting() {
    let app = app().await;
    let acme = org(&app, "acme").await;
    let job = acme.open(&app, "Nurse").await;
    acme.ok(
        &app,
        "PUT",
        &format!("/jobs/{}/valid-through", id(&job)),
        Some(json!({ "valid_through": "2030-03-01T12:00:00Z" })),
    )
    .await;
    let address = format!("/careers/acme/jobs/{}", id(&job));
    let script = r#"<script type="application/ld+json">"#;

    app.clock.set("2030-03-01T11:59:59Z".parse().unwrap());
    let offered = get(&app, &address).await;
    assert_eq!(offered.status, 200, "{}", offered.text);
    assert!(offered.text.contains(script), "{}", offered.text);
    assert!(
        offered
            .text
            .contains(r#""validThrough":"2030-03-01T12:00:00Z""#)
    );

    app.clock.set("2030-03-01T12:00:00Z".parse().unwrap());
    let expired = get(&app, &address).await;
    assert_eq!(expired.status, 200, "{}", expired.text);
    assert!(!expired.text.contains(script), "{}", expired.text);
    assert!(expired.text.contains("<h1>Nurse</h1>"), "{}", expired.text);
}

#[tokio::test]
async fn the_policy_allows_each_inline_script_of_the_real_shell() {
    let app = app().await;
    let page = get(&app, "/careers/acme/jobs/x/apply").await;
    let policy = header(&page, "content-security-policy");

    let mut inline = 0;
    for script in SHELL.split("<script").skip(1) {
        let (attributes, rest) = script.split_once('>').unwrap();
        if attributes.contains(" src=") {
            continue;
        }
        let text = rest.split_once("</script>").unwrap().0;
        let hash = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(text));
        assert!(policy.contains(&format!("'sha256-{hash}'")), "{text}");
        inline += 1;
    }
    assert!(inline >= 3, "the fixture is a production build");
    assert!(!policy.contains("script-src 'self' 'unsafe-inline'"));
}

#[tokio::test]
async fn a_site_and_an_organization_are_served() {
    let app = app().await;
    let acme = org(&app, "acme").await;
    acme.publish_site(
        &app,
        "care",
        Some("https://cdn.example.com/logo.png?a=1&b=2"),
    )
    .await;

    // A published site is enough for the organization page.
    let organization = get(&app, "/careers/acme").await;
    assert_eq!(organization.status, 200, "{}", organization.text);
    assert!(organization.text.contains("<title>acme</title>"));
    assert!(
        organization
            .text
            .contains(r#"<a href="/careers/acme/care">"#)
    );

    let job = acme.open(&app, "Nurse").await;
    let site = get(&app, "/careers/acme/care").await;

    assert_eq!(site.status, 200, "{}", site.text);
    for part in [
        "<title>acme</title>".to_owned(),
        r#"<meta name="description" content="We care for people."/>"#.to_owned(),
        r#"<meta property="og:image" content="https://cdn.example.com/logo.png?a=1&amp;b=2"/>"#
            .to_owned(),
        "<h1>Join us &amp; grow</h1>".to_owned(),
        r#""@type":"Organization""#.to_owned(),
        format!(r#"<a href="/careers/acme/jobs/{}">Nurse</a>"#, id(&job)),
    ] {
        assert!(site.text.contains(&part), "{part} is not in {}", site.text);
    }
}

#[tokio::test]
async fn a_city_is_escaped() {
    let app = app().await;
    let acme = org(&app, "acme").await;
    let draft = acme.draft(&app, "Nurse", "<img src=x>").await;
    let pending = acme.transition(&app, &draft, "submit", None).await;
    let job = acme.approve(&app, &pending).await;

    let page = get(&app, &format!("/careers/acme/jobs/{}", id(&job))).await;

    assert_eq!(page.status, 200, "{}", page.text);
    assert!(page.text.contains("&lt;img src=x&gt;"));
    assert!(!page.text.contains("<img src=x>"));
}

#[tokio::test]
async fn a_closed_or_filled_job_is_gone_and_shows_nothing_of_itself() {
    let app = app().await;
    let acme = org(&app, "acme").await;
    let closed = acme.closed(&app, "Secret Title").await;
    let closed_address = format!("/careers/acme/jobs/{}", id(&closed));

    // Nothing else is public, so there is nothing to link to.
    let alone = get(&app, &closed_address).await;
    assert_eq!(alone.status, 410, "{}", alone.text);
    assert_security_headers(&alone);
    assert_eq!(header(&alone, "cache-control"), "no-cache");
    assert!(alone.text.contains("This job has closed"));
    for absent in ["Secret Title", "<script", "<a ", "JobPosting"] {
        assert!(!alone.text.contains(absent), "{absent} in {}", alone.text);
    }

    let filled = acme.open(&app, "Filled").await;
    let opening = filled["openings"][0]["id"].as_str().unwrap().to_owned();
    acme.transition(&app, &filled, &format!("openings/{opening}/fill"), None)
        .await;
    acme.open(&app, "Still open").await;

    let gone = get(&app, &format!("/careers/acme/jobs/{}", id(&filled))).await;
    assert_eq!(gone.status, 410, "{}", gone.text);
    assert!(gone.text.contains(r#"<a href="/careers/acme">"#));
    let api = get(
        &app,
        &format!("/v1/public/organizations/acme/jobs/{}", id(&closed)),
    )
    .await;
    assert_eq!(api.status, 404, "the JSON API keeps its answer");
}

#[tokio::test]
async fn every_other_case_is_one_identical_404() {
    let app = app().await;
    let acme = org(&app, "acme").await;
    let globex = org(&app, "globex").await;
    let archived = org(&app, "initech").await;
    let draft = acme.draft(&app, "Draft", "Austin").await;
    let pending = acme.pending(&app, "Pending").await;
    let unpublished = acme.open(&app, "Unpublished").await;
    acme.transition(&app, &unpublished, "unpublish", None).await;
    let open = acme.open(&app, "Open").await;
    let closed = acme.closed(&app, "Closed").await;
    let foreign = globex.open(&app, "Foreign").await;
    let in_archived = archived.closed(&app, "Archived").await;
    let other_unit = call(
        &app.router,
        "POST",
        "/v1/business-units",
        &archived.owner,
        Some(json!({ "name": "Other unit", "country_code": "US" })),
    )
    .await;
    assert_eq!(other_unit.status, 201, "{}", other_unit.text);
    archived.ok(&app, "POST", "/archive", None).await;

    let job = |organization: &str, job: &str| format!("/careers/{organization}/jobs/{job}");
    let addresses = [
        job("acme", &id(&draft)),
        job("acme", &id(&pending)),
        job("acme", &id(&unpublished)),
        job("acme", &id(&foreign)),
        job("globex", &id(&open)),
        job("globex", &id(&closed)),
        job("initech", &id(&in_archived)),
        job("nobody", &id(&open)),
        job("acme", &uuid::Uuid::new_v4().to_string()),
        job("acme", "not-a-uuid"),
        "/careers/nobody".to_owned(),
        "/careers/initech".to_owned(),
        "/careers/a%00b".to_owned(),
        "/careers/acme/no-such-site".to_owned(),
        "/careers/acme/%FF".to_owned(),
    ];
    let first = shape(&get(&app, &addresses[0]).await);
    assert_eq!(first.0, 404, "{}", first.2);
    assert_eq!(first.2, SHELL, "the shell as it is");
    for address in &addresses {
        let response = get(&app, address).await;
        assert_eq!(shape(&response), first, "{address}");
        assert_eq!(header(&response, "x-robots-tag"), "noindex");
        assert_eq!(header(&response, "cache-control"), "no-cache");
        assert_security_headers(&response);
    }
}

#[tokio::test]
async fn a_page_of_the_web_app_is_the_shell_and_repeats_no_token() {
    let app = app().await;

    for address in [
        "/careers/acme/jobs/7/apply?token=s3cret",
        "/careers/acme/jobs/7/apply/confirm/s3cret",
        "/careers",
    ] {
        let response = get(&app, address).await;

        assert_eq!(response.status, 200, "{address}");
        assert_eq!(response.text, SHELL);
        assert_eq!(header(&response, "x-robots-tag"), "noindex");
        assert_eq!(header(&response, "cache-control"), "no-store");
        assert!(!format!("{:?}", response.headers).contains("s3cret"));
    }
}

#[tokio::test]
async fn without_a_shell_the_pages_have_no_script_and_the_web_app_is_unavailable() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let job = acme.open(&app, "Nurse").await;

    let page = get(&app, &format!("/careers/acme/jobs/{}", id(&job))).await;
    assert_eq!(page.status, 200, "{}", page.text);
    assert!(page.text.contains("<h1>Nurse</h1>"));
    assert_eq!(page.text.matches("<script").count(), 1, "the posting only");

    let apply = get(&app, &format!("/careers/acme/jobs/{}/apply", id(&job))).await;
    assert_eq!(apply.status, 503);
    assert_eq!(header(&apply, "content-type"), "text/html; charset=utf-8");
    assert!(!apply.text.contains("<script"));
    assert_eq!(get(&app, "/careers/nobody").await.status, 404);
}
