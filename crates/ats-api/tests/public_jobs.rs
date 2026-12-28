//! ATS-003 S3 criterion 8 and 10: the public job pages of job requisitions spec §7.6.
//!
//! - Only `open` jobs exist publicly: a draft, a pending, a closed, and a filled job, another
//!   organization's job, an unknown slug, an organization without an open job, and a job ID that
//!   is not a UUID all get the same `404`: the same status, the same headers apart from the
//!   trace ID, and the same body.
//! - No weights, knockout questions, scorecard, approvals, openings, or user IDs appear in any
//!   response, and every answer carries `Cache-Control: no-store`.
//! - An unpublished or closed job disappears at once.
//! - The routes are public: no credential, and a request with a session cookie or a key is
//!   answered the same.

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::business_units::IndustryVertical;
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, TestResponse, call};

struct Org {
    id: OrganizationId,
    unit: BusinessUnitId,
    owner: String,
    owner_id: ats_core::ids::UserId,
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
    Org {
        id,
        unit,
        owner,
        owner_id,
    }
}

fn content(title: &str) -> Value {
    json!({
        "title": title,
        "description": "Build and run the services.\n\n- Rust\n- SQL",
        "contract_type": "full_time",
        "location_subdivision_code": "US-TX",
        "location_city": "Austin",
        "salary_min_cents": 9_000_000,
        "salary_max_cents": 12_000_000,
        "salary_period": "year",
        "knockout_questions": [
            { "question": "Are you legally authorized to work in the United States?", "disqualifying_answer": "no" }
        ],
        "scorecard_template": { "attributes": [
            { "name": "Systems thinking", "description": "Designs for failure." }
        ] },
        "requirements_json": { "criteria": [
            { "name": "Rust", "description": "Production services.", "weight": 70, "must_have": true },
            { "name": "SQL", "description": "Queries and schemas.", "weight": 30, "must_have": false },
        ] },
    })
}

impl Org {
    async fn call(&self, app: &AuthApp, method: &str, uri: &str, body: Option<Value>) -> Value {
        let response = call(&app.router, method, uri, &self.owner, body).await;
        assert!(
            response.status.is_success(),
            "{method} {uri}: {}",
            response.text
        );
        response.json()
    }

    fn jobs(&self) -> String {
        format!("/v1/business-units/{}/jobs", self.unit)
    }

    /// A draft job with everything it needs to be submitted.
    async fn draft(&self, app: &AuthApp, title: &str) -> Value {
        self.call(app, "POST", &self.jobs(), Some(content(title)))
            .await
    }

    async fn transition(
        &self,
        app: &AuthApp,
        job: &Value,
        operation: &str,
        body: Option<Value>,
    ) -> Value {
        let uri = format!(
            "{}/{}/{operation}",
            self.jobs(),
            job["id"].as_str().unwrap()
        );
        self.call(app, "POST", &uri, body).await
    }

    async fn pending(&self, app: &AuthApp, title: &str) -> Value {
        let job = self.draft(app, title).await;
        self.transition(app, &job, "submit", None).await
    }

    /// An `open` job: submitted and approved by the owner.
    async fn open(&self, app: &AuthApp, title: &str) -> Value {
        let pending = self.pending(app, title).await;
        let approval = pending["pending_approval"]["id"].clone();
        self.transition(
            app,
            &pending,
            "approve",
            Some(json!({ "approval_id": approval })),
        )
        .await
    }
}

async fn public(app: &AuthApp, uri: &str) -> TestResponse {
    common::get(&app.router, uri).await
}

/// The parts of a response that must be identical for every way of finding nothing: the status,
/// the headers but the request ID, and the body but its trace ID.
fn shape(response: &TestResponse) -> (u16, Vec<(String, String)>, Value) {
    let mut headers: Vec<(String, String)> = response
        .headers
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "date" | "x-request-id"))
        .map(|(name, value)| (name.as_str().to_owned(), value.to_str().unwrap().to_owned()))
        .collect();
    headers.sort();
    let mut body = response.json();
    body.as_object_mut().unwrap().remove("trace_id");
    (response.status.as_u16(), headers, body)
}

fn id(job: &Value) -> String {
    job["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn nothing_to_show_is_one_identical_404() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let globex = org(&app, "globex").await;
    // An organization that exists and has no open job.
    let _quiet = org(&app, "quiet").await;

    let draft = acme.draft(&app, "Draft job").await;
    let pending = acme.pending(&app, "Pending job").await;
    let closed = acme.open(&app, "Closed job").await;
    acme.transition(&app, &closed, "close", None).await;
    let filled = acme.open(&app, "Filled job").await;
    let opening = filled["openings"][0]["id"].as_str().unwrap().to_owned();
    let filled_now = acme
        .transition(&app, &filled, &format!("openings/{opening}/fill"), None)
        .await;
    assert_eq!(filled_now["status"], "filled");
    let open = acme.open(&app, "Open job").await;
    let foreign = globex.open(&app, "Foreign job").await;

    // The open job is there, so the 404s below are not an empty organization.
    let found = public(
        &app,
        &format!("/v1/public/organizations/acme/jobs/{}", id(&open)),
    )
    .await;
    assert_eq!(found.status, 200, "{}", found.text);

    let unknown = uuid::Uuid::new_v4();
    let uris = [
        format!("/v1/public/organizations/acme/jobs/{}", id(&draft)),
        format!("/v1/public/organizations/acme/jobs/{}", id(&pending)),
        format!("/v1/public/organizations/acme/jobs/{}", id(&closed)),
        format!("/v1/public/organizations/acme/jobs/{}", id(&filled)),
        // Another organization's open job under this slug, and this one's under another.
        format!("/v1/public/organizations/acme/jobs/{}", id(&foreign)),
        format!("/v1/public/organizations/globex/jobs/{}", id(&open)),
        // An unknown slug with a job that exists, and an organization without an open job.
        format!("/v1/public/organizations/nobody/jobs/{}", id(&open)),
        format!("/v1/public/organizations/quiet/jobs/{}", id(&open)),
        format!("/v1/public/organizations/quiet/jobs/{unknown}"),
        format!("/v1/public/organizations/acme/jobs/{unknown}"),
        "/v1/public/organizations/acme/jobs/not-a-uuid".to_owned(),
        "/v1/public/organizations/%FF/jobs".to_owned(),
        // The list of an unknown organization and of one without an open job.
        "/v1/public/organizations/nobody/jobs".to_owned(),
        "/v1/public/organizations/quiet/jobs".to_owned(),
    ];
    let mut shapes = Vec::new();
    for uri in &uris {
        let response = public(&app, uri).await;
        assert_eq!(response.status, 404, "{uri}: {}", response.text);
        assert_eq!(
            response.headers["cache-control"], "no-store",
            "{uri}: a refusal is never cached"
        );
        shapes.push((uri, shape(&response)));
    }
    let (first_uri, first) = &shapes[0];
    for (uri, shape) in &shapes {
        assert_eq!(shape, first, "{uri} differs from {first_uri}");
    }
    assert_eq!(first.2["type"], "urn:talvoro:problem:not-found");
    // The body names no slug, job, or organization.
    let text = first.2.to_string();
    for secret in [id(&draft), "acme".to_owned(), "globex".to_owned()] {
        assert!(!text.contains(&secret), "{text}");
    }

    // The same answers with a session cookie and with a key: the routes read no credential.
    let with_cookie = call(&app.router, "GET", &uris[0], &acme.owner, None).await;
    assert_eq!(shape(&with_cookie), *first);
    // A public read writes nothing: no audit row.
    let mut tx = testing::tenant_tx(&app.pool, acme.id).await;
    let audit = testing::count_rows(&mut tx, "audit_logs").await;
    tx.commit().await.unwrap();
    let _ = public(&app, &uris[0]).await;
    let mut tx = testing::tenant_tx(&app.pool, acme.id).await;
    assert_eq!(testing::count_rows(&mut tx, "audit_logs").await, audit);
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn an_open_job_is_public_without_its_secrets() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let job = acme.open(&app, "Platform Engineer").await;

    // The organization's name stands in until the unit has a display name.
    let page = public(
        &app,
        &format!("/v1/public/organizations/acme/jobs/{}", id(&job)),
    )
    .await;
    assert_eq!(page.status, 200, "{}", page.text);
    assert_eq!(page.headers["cache-control"], "no-store");
    let body = page.json();
    assert_eq!(body["id"], id(&job));
    assert_eq!(body["title"], "Platform Engineer");
    assert_eq!(body["language"], "en-US");
    assert_eq!(body["workplace_type"], "onsite");
    assert_eq!(body["business_unit"], json!({ "display_name": "acme" }));
    assert_eq!(
        body["location"],
        json!({ "country_code": "US", "subdivision_code": "US-TX", "city": "Austin" })
    );
    assert_eq!(
        body["contract_type"],
        json!({ "id": "full_time", "label": "Full-time employee" })
    );
    assert_eq!(
        body["salary"],
        json!({ "min_cents": 9_000_000, "max_cents": 12_000_000, "currency": "USD", "period": "year" })
    );
    assert_eq!(
        body["description"],
        "Build and run the services.\n\n- Rust\n- SQL"
    );
    assert_eq!(
        body["requirements"],
        json!([
            { "name": "Rust", "description": "Production services.", "must_have": true },
            { "name": "SQL", "description": "Queries and schemas.", "must_have": false },
        ])
    );
    assert!(body["opened_at"].is_string());

    // Never the weights, the knockout questions, the scorecard, the approvals, the openings, or
    // any user or API key ID: neither as a member nor as a value.
    let list = public(&app, "/v1/public/organizations/acme/jobs").await;
    assert_eq!(list.status, 200, "{}", list.text);
    assert_eq!(list.headers["cache-control"], "no-store");
    for text in [&page.text, &list.text] {
        for forbidden in [
            "weight",
            "knockout",
            "scorecard",
            "disqualifying",
            "approval",
            "openings",
            "headcount",
            "created_by",
            "submitted_by",
            "compliance",
            "authorized to work",
            "Systems thinking",
            &acme.owner_id.to_string(),
            &acme.id.to_string(),
            &acme.unit.to_string(),
        ] {
            assert!(!text.contains(forbidden), "{forbidden} in {text}");
        }
    }
    let list = list.json();
    assert_eq!(list["organization"], json!({ "name": "acme" }));
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert!(list["next_cursor"].is_null());
    let item = &list["items"][0];
    assert_eq!(item["id"], id(&job));
    assert!(
        item.get("description").is_none(),
        "the list has no description"
    );
    assert!(item.get("requirements").is_none());

    // The unit's display name, when it has one, replaces the organization's name.
    let renamed = call(
        &app.router,
        "PATCH",
        &format!("/v1/business-units/{}", acme.unit),
        &acme.owner,
        Some(json!({ "branding_config": { "display_name": "Acme Talent" } })),
    )
    .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
    let page = public(
        &app,
        &format!("/v1/public/organizations/acme/jobs/{}", id(&job)),
    )
    .await;
    assert_eq!(page.json()["business_unit"]["display_name"], "Acme Talent");
    // The unit's own name never leaks.
    assert!(!page.text.contains("US Unit") && !page.text.contains("Main"));
}

#[tokio::test]
async fn an_unpublished_or_closed_job_disappears_at_once() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let job = acme.open(&app, "Support").await;
    let uri = format!("/v1/public/organizations/acme/jobs/{}", id(&job));
    assert_eq!(public(&app, &uri).await.status, 200);
    assert_eq!(
        public(&app, "/v1/public/organizations/acme/jobs")
            .await
            .status,
        200
    );

    acme.transition(&app, &job, "unpublish", None).await;
    assert_eq!(public(&app, &uri).await.status, 404);
    assert_eq!(
        public(&app, "/v1/public/organizations/acme/jobs")
            .await
            .status,
        404
    );

    // Approved again, it is back; closed, it is gone for good.
    let pending = acme.transition(&app, &job, "submit", None).await;
    acme.transition(
        &app,
        &job,
        "approve",
        Some(json!({ "approval_id": pending["pending_approval"]["id"] })),
    )
    .await;
    assert_eq!(public(&app, &uri).await.status, 200);
    acme.transition(&app, &job, "close", None).await;
    assert_eq!(public(&app, &uri).await.status, 404);
}

#[tokio::test]
async fn a_cursor_with_no_remaining_open_jobs_yields_an_empty_terminal_page() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let a = acme.open(&app, "First Engineer").await;
    let b = acme.open(&app, "Second Engineer").await;
    let list = "/v1/public/organizations/acme/jobs";
    let first = public(&app, &format!("{list}?limit=1")).await;
    assert_eq!(first.status, 200, "{}", first.text);
    let first = first.json();
    let cursor = first["next_cursor"].as_str().expect("another page follows");
    let (remaining, removed) = if first["items"][0]["id"] == id(&a) {
        (&a, &b)
    } else {
        (&b, &a)
    };

    acme.transition(&app, removed, "unpublish", None).await;
    let next = format!("{list}?limit=1&cursor={cursor}");
    let terminal = public(&app, &next).await;
    assert_eq!(terminal.status, 200, "{}", terminal.text);
    assert_eq!(terminal.headers["cache-control"], "no-store");
    assert_eq!(
        terminal.json(),
        json!({
            "organization": first["organization"],
            "items": [],
            "next_cursor": null,
        })
    );

    acme.transition(&app, remaining, "unpublish", None).await;
    let empty = public(&app, &next).await;
    let unknown = public(
        &app,
        &format!("/v1/public/organizations/unknown/jobs?limit=1&cursor={cursor}"),
    )
    .await;
    assert_eq!(empty.status, 404);
    assert_eq!(shape(&empty), shape(&unknown));
}

#[tokio::test]
async fn the_list_pages_newest_first_and_rejects_bad_parameters() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let mut ids = Vec::new();
    for n in 0..3 {
        ids.push(id(&acme.open(&app, &format!("Job {n}")).await));
    }
    let first = public(&app, "/v1/public/organizations/acme/jobs?limit=2").await;
    assert_eq!(first.status, 200, "{}", first.text);
    let first = first.json();
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    let cursor = first["next_cursor"]
        .as_str()
        .expect("another page follows")
        .to_owned();
    let second = public(
        &app,
        &format!("/v1/public/organizations/acme/jobs?limit=2&cursor={cursor}"),
    )
    .await;
    assert_eq!(second.status, 200, "{}", second.text);
    let second = second.json();
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert!(second["next_cursor"].is_null());

    let mut seen: Vec<String> = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(second["items"].as_array().unwrap())
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect();
    // Every job once, newest `opened_at` first (the test clock stands still: then by ID).
    let mut expected = ids.clone();
    expected.sort();
    expected.reverse();
    assert_eq!(seen, expected);
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 3);

    for bad in ["limit=0", "limit=101", "limit=x", "cursor=not-a-cursor"] {
        let response = public(&app, &format!("/v1/public/organizations/acme/jobs?{bad}")).await;
        assert_eq!(response.status, 400, "{bad}: {}", response.text);
        assert_eq!(response.headers["cache-control"], "no-store");
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:malformed-request"
        );
    }
}

#[tokio::test]
async fn the_application_form_shows_questions_without_their_answers() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let job = acme.open(&app, "Platform Engineer").await;
    let base = format!("/v1/public/organizations/acme/jobs/{}", id(&job));

    let response = public(&app, &format!("{base}/application-form")).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.headers["cache-control"], "no-store");
    assert!(
        !response.text.contains("disqualifying"),
        "{}",
        response.text
    );
    let form = response.json();
    assert_eq!(
        form["job"],
        json!({ "id": id(&job), "title": "Platform Engineer", "language": "en-US" })
    );
    assert_eq!(
        form["knockout_questions"],
        json!([{
            "id": job["knockout_questions"][0]["id"],
            "question": job["knockout_questions"][0]["question"],
        }])
    );
    // A US job asks for no tax ID.
    assert!(form["tax_id"].is_null());
    assert_eq!(
        form["privacy"]["purposes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|purpose| purpose["purpose"].clone())
            .collect::<Vec<_>>(),
        [json!("ai_scoring"), json!("talent_pool")]
    );
    assert_eq!(
        form["files"],
        json!({ "accepted": ["pdf", "docx", "jpeg", "png"], "max_bytes": 10_485_760 })
    );
    let notice = &form["privacy"]["privacy_notice"];
    assert!(!notice["text"].as_str().unwrap().contains("{{"), "{notice}");

    // The job page and the form name the same question set, in every locale.
    let page = public(&app, &base).await.json();
    assert_eq!(page["form_revision"], form["form_revision"]);
    let translated = public(&app, &format!("{base}/application-form?locale=pt-BR"))
        .await
        .json();
    assert_eq!(translated["form_revision"], form["form_revision"]);
    assert_ne!(
        translated["privacy"]["privacy_notice"]["sha256"],
        notice["sha256"]
    );
}

#[tokio::test]
async fn the_application_form_of_a_job_that_is_not_public_is_the_same_404() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let draft = acme.draft(&app, "Draft job").await;
    let open = acme.open(&app, "Open job").await;
    let unknown = public(
        &app,
        &format!("/v1/public/organizations/nobody/jobs/{}", id(&open)),
    )
    .await;
    for uri in [
        format!(
            "/v1/public/organizations/acme/jobs/{}/application-form",
            id(&draft)
        ),
        format!(
            "/v1/public/organizations/nobody/jobs/{}/application-form",
            id(&open)
        ),
        "/v1/public/organizations/acme/jobs/not-a-uuid/application-form".to_owned(),
    ] {
        let response = public(&app, &uri).await;
        assert_eq!(shape(&response), shape(&unknown), "{uri}");
    }
}

impl Org {
    async fn valid_through(
        &self,
        app: &AuthApp,
        token: &str,
        job: &Value,
        body: Value,
    ) -> TestResponse {
        let uri = format!("{}/{}/valid-through", self.jobs(), id(job));
        call(&app.router, "PUT", &uri, token, Some(body)).await
    }
}

/// The details of the `job.valid_through_changed` rows of one job.
async fn changes_of_valid_through(app: &AuthApp, org: &Org, job: &Value) -> Vec<Value> {
    let uri = format!("/v1/audit-logs?subject_kind=job&subject_id={}", id(job));
    let trail = org.call(app, "GET", &uri, None).await;
    trail["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["action"] == "job.valid_through_changed")
        .map(|row| row["details"].clone())
        .collect()
}

/// Career builder v2 §5.2: a draft saves the date like any field; an open job changes it alone.
#[tokio::test]
async fn an_open_job_extends_and_clears_valid_through_with_an_audit_row() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let mut body = content("Engineer");
    body["valid_through"] = json!("2027-03-01T23:59:00Z");
    body["location_postal_code"] = json!("78701");
    let draft = acme.call(&app, "POST", &acme.jobs(), Some(body)).await;
    assert_eq!(draft["valid_through"], "2027-03-01T23:59:00Z");

    let on_draft = acme
        .valid_through(&app, &acme.owner, &draft, json!({ "valid_through": null }))
        .await;
    assert_eq!(on_draft.status, 409, "{}", on_draft.text);

    let pending = acme.transition(&app, &draft, "submit", None).await;
    let approval = pending["pending_approval"]["id"].clone();
    let open = acme
        .transition(
            &app,
            &pending,
            "approve",
            Some(json!({ "approval_id": approval })),
        )
        .await;
    assert_eq!(open["valid_through"], "2027-03-01T23:59:00Z");

    for bad in [json!({}), json!({ "valid_through": "2027-03-01" })] {
        let refused = acme.valid_through(&app, &acme.owner, &open, bad).await;
        assert_eq!(refused.status, 422, "{}", refused.text);
    }
    let extend = json!({ "valid_through": "2027-06-01T12:00:00Z" });
    for _ in 0..2 {
        let extended = acme
            .valid_through(&app, &acme.owner, &open, extend.clone())
            .await;
        assert_eq!(extended.status, 200, "{}", extended.text);
        assert_eq!(extended.json()["status"], "open");
    }
    // The same value again records nothing.
    assert_eq!(
        changes_of_valid_through(&app, &acme, &open).await,
        [json!({ "previous": "2027-03-01T23:59:00Z", "valid_through": "2027-06-01T12:00:00Z" })]
    );

    let page = public(
        &app,
        &format!("/v1/public/organizations/acme/jobs/{}", id(&open)),
    )
    .await
    .json();
    assert_eq!(page["valid_through"], "2027-06-01T12:00:00Z");
    assert_eq!(page["postal_code"], "78701");

    // A passed date is stored and closes nothing.
    let passed = acme
        .valid_through(
            &app,
            &acme.owner,
            &open,
            json!({ "valid_through": "2020-01-01T00:00:00Z" }),
        )
        .await;
    assert_eq!(passed.json()["status"], "open", "{}", passed.text);
    let cleared = acme
        .valid_through(&app, &acme.owner, &open, json!({ "valid_through": null }))
        .await;
    assert_eq!(cleared.json()["valid_through"], Value::Null);

    acme.transition(&app, &open, "close", None).await;
    let closed = acme
        .valid_through(&app, &acme.owner, &open, extend.clone())
        .await;
    assert_eq!(closed.status, 409, "{}", closed.text);
}

/// Career builder v2 §8.1: a passed date takes the job out of the search engines and the feed,
/// and leaves it open.
#[tokio::test]
async fn a_passed_valid_through_removes_the_posting_and_the_feed_entry() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let mut body = content("Engineer");
    body["valid_through"] = json!("2030-03-01T12:00:00Z");
    body["location_postal_code"] = json!("78701");
    acme.call(
        &app,
        "PATCH",
        &format!("/v1/business-units/{}", acme.unit),
        Some(json!({ "website_url": "https://acme.example/" })),
    )
    .await;
    let draft = acme.call(&app, "POST", &acme.jobs(), Some(body)).await;
    let pending = acme.transition(&app, &draft, "submit", None).await;
    let approval = pending["pending_approval"]["id"].clone();
    let dated = acme
        .transition(
            &app,
            &pending,
            "approve",
            Some(json!({ "approval_id": approval })),
        )
        .await;
    let undated = acme.open(&app, "Designer").await;
    let page = format!("/v1/public/organizations/acme/jobs/{}", id(&dated));
    let feed = "/v1/public/organizations/acme/feeds/jobs.xml";

    app.clock.set("2030-03-01T11:59:59Z".parse().unwrap());
    let posting = public(&app, &page).await.json()["posting_json_ld"].clone();
    assert_eq!(posting["validThrough"], "2030-03-01T12:00:00Z", "{posting}");
    assert_eq!(posting["jobLocation"]["address"]["postalCode"], "78701");
    assert_eq!(
        posting["hiringOrganization"]["sameAs"],
        "https://acme.example/"
    );
    let xml = public(&app, feed).await.text;
    assert!(xml.contains(&id(&dated)), "{xml}");
    assert!(xml.contains("<postalcode>78701</postalcode>"), "{xml}");

    app.clock.set("2030-03-01T12:00:00Z".parse().unwrap());
    let expired = public(&app, &page).await;
    assert_eq!(expired.status, 200, "{}", expired.text);
    assert_eq!(expired.json()["posting_json_ld"], Value::Null);
    assert_eq!(expired.json()["valid_through"], "2030-03-01T12:00:00Z");
    let xml = public(&app, feed).await.text;
    assert!(!xml.contains(&id(&dated)), "{xml}");
    assert!(xml.contains(&id(&undated)), "{xml}");
}

#[tokio::test]
async fn valid_through_is_tenant_scoped_permissioned_and_atomic_with_its_audit_row() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let globex = org(&app, "globex").await;
    let open = acme.open(&app, "Engineer").await;
    let change = json!({ "valid_through": "2027-06-01T12:00:00Z" });

    let foreign = acme
        .valid_through(&app, &globex.owner, &open, change.clone())
        .await;
    assert_eq!(foreign.status, 404, "{}", foreign.text);

    let user = testing::insert_user(
        &app.pool,
        acme.id,
        "interviewer@acme.example.com",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        acme.id,
        user,
        acme.unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    let interviewer = common::session_for(&app.pool, acme.id, user).await;
    let refused = acme
        .valid_through(&app, &interviewer, &open, change.clone())
        .await;
    assert_eq!(refused.status, 403, "{}", refused.text);

    for statement in [
        "CREATE FUNCTION refuse_audit() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN RAISE EXCEPTION 'test audit failure'; END $$",
        "CREATE TRIGGER refuse_audit BEFORE INSERT ON audit_logs \
         FOR EACH ROW EXECUTE FUNCTION refuse_audit()",
    ] {
        sqlx::query(statement).execute(&app.pool).await.unwrap();
    }
    let failed = acme
        .valid_through(&app, &acme.owner, &open, change.clone())
        .await;
    assert_eq!(failed.status, 500, "{}", failed.text);
    let uri = format!("{}/{}", acme.jobs(), id(&open));
    let job = acme.call(&app, "GET", &uri, None).await;
    assert_eq!(job["valid_through"], Value::Null);
    assert!(
        changes_of_valid_through(&app, &acme, &open)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_unit_saves_reads_and_clears_its_company_fields() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let uri = format!("/v1/business-units/{}", acme.unit);
    let fields = json!({
        "industry_vertical": "tech_startup",
        "company_summary": "  We build hiring software.  ",
        "website_url": "https://acme.example/careers",
    });
    let saved = acme.call(&app, "PATCH", &uri, Some(fields)).await;
    assert_eq!(saved["industry_vertical"], "tech_startup");
    assert_eq!(saved["company_summary"], "We build hiring software.");
    assert_eq!(saved["website_url"], "https://acme.example/careers");
    // A change of something else keeps them.
    let renamed = acme
        .call(&app, "PATCH", &uri, Some(json!({ "name": "Acme Two" })))
        .await;
    assert_eq!(renamed["website_url"], saved["website_url"]);

    let refused = call(
        &app.router,
        "PATCH",
        &uri,
        &acme.owner,
        Some(json!({ "website_url": "https://user@acme.example" })),
    )
    .await;
    assert_eq!(refused.status, 422, "{}", refused.text);

    let cleared = acme
        .call(
            &app,
            "PATCH",
            &uri,
            Some(json!({
                "industry_vertical": null, "company_summary": null, "website_url": null,
            })),
        )
        .await;
    for member in ["industry_vertical", "company_summary", "website_url"] {
        assert_eq!(cleared[member], Value::Null, "{member}");
    }

    let created = acme
        .call(
            &app,
            "POST",
            "/v1/business-units",
            Some(json!({
                "name": "Client", "country_code": "US", "industry_vertical": "healthcare",
            })),
        )
        .await;
    assert_eq!(created["industry_vertical"], "healthcare");
}

/// Every value of the enum passes the column's `CHECK`.
#[tokio::test]
async fn every_industry_vertical_is_stored() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let uri = format!("/v1/business-units/{}", acme.unit);
    for vertical in IndustryVertical::ALL {
        let body = json!({ "industry_vertical": vertical.as_str() });
        let saved = acme.call(&app, "PATCH", &uri, Some(body)).await;
        assert_eq!(saved["industry_vertical"], vertical.as_str());
    }
}
