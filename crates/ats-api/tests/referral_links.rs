//! The referral link operations and the XML job feed over HTTP (career-site-and-fast-apply
//! §§7.7, 7.10).

mod common;

use ats_api::openapi;
use ats_core::auth::OrgRole;
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, call};

fn document() -> Value {
    serde_json::from_str(&openapi::to_json()).unwrap()
}

#[test]
fn referral_link_operations_are_served_as_published() {
    let doc = document();
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    let unit = "/v1/business-units/{business_unit_id}";
    for (path, method, statuses) in [
        (
            format!("{unit}/jobs/{{job_id}}/referral-links"),
            "post",
            &["200", "201", "401", "403", "404", "409"][..],
        ),
        (
            format!("{unit}/referral-links"),
            "get",
            &["200", "400", "401", "403", "404"][..],
        ),
    ] {
        let operation = &doc["paths"][&path][method];
        for status in statuses {
            assert!(
                operation["responses"][status].is_object(),
                "{method} {path} {status}"
            );
        }
        assert!(
            operation.get("x-contract-only").is_none(),
            "{method} {path}"
        );
        assert!(
            served["paths"][&path][method].is_object(),
            "{method} {path}"
        );
    }
}

#[test]
fn a_referral_link_carries_no_candidate_data() {
    let doc = document();
    let members = |schema: &str| -> Vec<String> {
        let mut names: Vec<String> = doc["components"]["schemas"][schema]["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("{schema}"))
            .keys()
            .cloned()
            .collect();
        names.sort();
        names
    };
    assert_eq!(
        members("ReferralLink"),
        ["created_at", "id", "job_id", "url"]
    );
    assert_eq!(
        members("ReferralLinkItem"),
        ["applications", "id", "job", "url"]
    );
    assert_eq!(members("ReferralLinkJob"), ["id", "status", "title"]);
    assert_eq!(members("ReferralLinkList"), ["items", "next_cursor"]);
}

#[test]
fn the_public_job_serves_its_job_posting() {
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    let body = &served["components"]["schemas"]["PublicJobBody"];
    let own = body["allOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["properties"]["posting_json_ld"].is_object())
        .expect("posting_json_ld");
    assert!(
        own["required"]
            .as_array()
            .unwrap()
            .contains(&json!("posting_json_ld"))
    );
}

/// An organization with an owner's session and one open job.
struct World {
    organization: ats_core::ids::OrganizationId,
    owner: String,
    unit: String,
    job: String,
}

async fn world(app: &AuthApp, slug: &str) -> World {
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
    let unit = unit.as_uuid().to_string();
    let jobs = format!("/v1/business-units/{unit}/jobs");
    let send = async |uri: String, body: Option<Value>| {
        let response = call(&app.router, "POST", &uri, &owner, body).await;
        assert!(response.status.is_success(), "{uri}: {}", response.text);
        response.json()
    };
    let content = json!({
        "title": "Backend <Engineer> & \"Friends\"",
        "description": "Build and run the services.",
        "contract_type": "full_time",
        "location_subdivision_code": "US-TX",
        "location_city": "Austin",
        "scorecard_template": { "attributes": [
            { "name": "Systems thinking", "description": "Designs for failure." }
        ] },
        "requirements_json": { "criteria": [
            { "name": "Rust", "description": "Services.", "weight": 100, "must_have": true },
        ] },
    });
    let draft = send(jobs.clone(), Some(content)).await;
    let job = draft["id"].as_str().unwrap().to_owned();
    let pending = send(format!("{jobs}/{job}/submit"), None).await;
    let approval = json!({ "approval_id": pending["pending_approval"]["id"] });
    send(format!("{jobs}/{job}/approve"), Some(approval)).await;
    World {
        organization: id,
        owner,
        unit,
        job,
    }
}

#[tokio::test]
async fn a_user_gets_one_link_per_job_and_lists_it_with_its_count() {
    let app = AuthApp::new().await;
    let acme = world(&app, "acme").await;
    let globex = world(&app, "globex").await;
    let unit = format!("/v1/business-units/{}", acme.unit);
    let create = format!("{unit}/jobs/{}/referral-links", acme.job);

    let made = call(&app.router, "POST", &create, &acme.owner, None).await;
    assert_eq!(made.status, 201, "{}", made.text);
    let again = call(&app.router, "POST", &create, &acme.owner, None).await;
    assert_eq!(again.status, 200, "{}", again.text);
    assert_eq!(made.json(), again.json());
    let url = made.json()["url"].as_str().unwrap().to_owned();
    let (page, code) = url.split_once("?ref=").unwrap();
    assert!(
        page.ends_with(&format!("/careers/acme/jobs/{}", acme.job)),
        "{url}"
    );
    assert_eq!(code.len(), 22);

    let list = call(
        &app.router,
        "GET",
        &format!("{unit}/referral-links"),
        &acme.owner,
        None,
    )
    .await;
    assert_eq!(list.status, 200, "{}", list.text);
    let item = &list.json()["items"][0];
    assert_eq!(item["url"], url);
    assert_eq!(item["applications"], 0);
    assert_eq!(item["job"]["id"], acme.job);
    assert_eq!(item["job"]["status"], "open");
    assert_eq!(list.json()["next_cursor"], Value::Null);
    for query in ["limit=0", "limit=101", "cursor=no"] {
        let uri = format!("{unit}/referral-links?{query}");
        let refused = call(&app.router, "GET", &uri, &acme.owner, None).await;
        assert_eq!(refused.status, 400, "{query}: {}", refused.text);
    }

    // Another organization's job under this unit, and this organization's unit for another.
    let foreign = format!("{unit}/jobs/{}/referral-links", globex.job);
    let refused = call(&app.router, "POST", &foreign, &acme.owner, None).await;
    assert_eq!(refused.status, 404, "{}", refused.text);
    let refused = call(&app.router, "POST", &create, &globex.owner, None).await;
    assert_eq!(refused.status, 404, "{}", refused.text);

    let close = format!("{unit}/jobs/{}/close", acme.job);
    let closed = call(&app.router, "POST", &close, &acme.owner, None).await;
    assert!(closed.status.is_success(), "{}", closed.text);
    let refused = call(&app.router, "POST", &create, &acme.owner, None).await;
    assert_eq!(refused.status, 409, "{}", refused.text);
}

#[tokio::test]
async fn an_archived_units_open_job_takes_no_referral_link_until_it_is_unarchived() {
    let app = AuthApp::new().await;
    let acme = world(&app, "acme").await;
    testing::create_business_unit(&app.pool, acme.organization, "second").await;
    let unit = format!("/v1/business-units/{}", acme.unit);
    let create = format!("{unit}/jobs/{}/referral-links", acme.job);
    let post = async |uri: &str| call(&app.router, "POST", uri, &acme.owner, None).await;
    let archive = format!("{unit}/archive");
    let unarchive = format!("{unit}/unarchive");
    let refused_as_closed = |response: &common::TestResponse| {
        assert_eq!(response.status, 409, "{}", response.text);
        let body = response.json();
        let kind = body["type"].as_str().unwrap();
        assert!(kind.ends_with("job-state-conflict"), "{body}");
        assert_eq!(body["detail"], "The job does not accept applications.");
    };

    assert_eq!(post(&archive).await.status, 200);
    refused_as_closed(&post(&create).await);
    assert_eq!(post(&unarchive).await.status, 200);
    // The refusal stored nothing, so this is the first link.
    let made = post(&create).await;
    assert_eq!(made.status, 201, "{}", made.text);

    assert_eq!(post(&archive).await.status, 200);
    refused_as_closed(&post(&create).await);
    assert_eq!(post(&unarchive).await.status, 200);
    let kept = post(&create).await;
    assert_eq!(kept.status, 200, "{}", kept.text);
    assert_eq!(kept.json()["url"], made.json()["url"]);
}

#[tokio::test]
async fn the_job_feed_is_cached_and_every_miss_is_the_public_404() {
    let app = AuthApp::new().await;
    let acme = world(&app, "acme").await;
    let _quiet = testing::create_organization(&app.pool, "quiet").await;
    let feed = "/v1/public/organizations/acme/feeds/jobs.xml";

    let found = common::get(&app.router, feed).await;

    assert_eq!(found.status, 200, "{}", found.text);
    assert_eq!(
        found.headers["content-type"],
        "application/xml; charset=utf-8"
    );
    assert_eq!(found.headers["cache-control"], "public, max-age=300");
    assert!(
        found
            .text
            .contains("<title>Backend &lt;Engineer&gt; &amp; &quot;Friends&quot;</title>")
    );
    assert!(found.text.contains(&format!(
        "/careers/acme/jobs/{}?utm_source=job_feed</url>",
        acme.job
    )));

    let shape = |response: &common::TestResponse| {
        let mut body = response.json();
        body.as_object_mut().unwrap().remove("trace_id");
        (
            response.status.as_u16(),
            response.headers["cache-control"].clone(),
            body,
        )
    };
    let public_miss =
        shape(&common::get(&app.router, "/v1/public/organizations/nobody/jobs").await);
    assert_eq!(public_miss.0, 404);
    for uri in [
        "/v1/public/organizations/nobody/feeds/jobs.xml",
        "/v1/public/organizations/quiet/feeds/jobs.xml",
        "/v1/public/organizations/acme/feeds/jobs.xml?career_site=nothing",
        "/v1/public/organizations/acme/feeds/jobs.xml?career_site=%00",
    ] {
        assert_eq!(
            shape(&common::get(&app.router, uri).await),
            public_miss,
            "{uri}"
        );
    }
}
