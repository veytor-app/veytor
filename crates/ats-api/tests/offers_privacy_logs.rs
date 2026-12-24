//! Offers spec §9 S2.8, REL-08: no log line carries the token of a shared offer link.
//!
//! Alone in its binary: `tracing` caches each callsite's interest process-wide, so a capturing
//! subscriber must not race other tests. The test runs on one thread.

mod common;

use ats_core::auth::OrgRole;
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, CapturedLogs, TestResponse, call};

fn ok(response: &TestResponse, status: u16) -> Value {
    assert_eq!(response.status, status, "{}", response.text);
    response.json()
}

#[tokio::test]
async fn a_shared_link_appears_in_no_log() {
    let logs = CapturedLogs::default();
    let guard = logs.install();
    let app = AuthApp::new().await;
    let (org, unit) = testing::create_organization(&app.pool, "offer-logs").await;
    let owner_id =
        testing::insert_user(&app.pool, org, "owner@example.com", OrgRole::Owner, None).await;
    let owner = common::session_for(&app.pool, org, owner_id).await;
    let post = async |uri: String, body: Value, status: u16| {
        ok(
            &call(&app.router, "POST", &uri, &owner, Some(body)).await,
            status,
        )
    };
    let base = format!("/v1/business-units/{unit}");
    let id = |value: &Value| value["id"].as_str().expect("an ID").to_owned();

    let job = post(
        format!("{base}/jobs"),
        json!({
            "title": "Backend Engineer",
            "description": "Build and run the services.",
            "contract_type": "full_time",
            "location_subdivision_code": "US-TX",
            "openings": [{}],
            "requirements_json": { "criteria": [
                { "name": "Rust", "description": "Services.", "weight": 100, "must_have": true },
            ] },
        }),
        201,
    )
    .await;
    let job_uri = format!("{base}/jobs/{}", id(&job));
    let submitted = post(format!("{job_uri}/submit"), json!({}), 200).await;
    let approval = json!({ "approval_id": submitted["pending_approval"]["id"] });
    post(format!("{job_uri}/approve"), approval, 200).await;
    let candidate = post(
        format!("{base}/candidates"),
        json!({ "full_name": "Candidate", "email": "c@example.com" }),
        201,
    )
    .await;
    let application = post(
        format!("{job_uri}/applications"),
        json!({ "candidate_id": id(&candidate) }),
        201,
    )
    .await;
    let offer = post(
        format!("{base}/applications/{}/offers", id(&application)),
        json!({
            "job_opening_id": job["openings"][0]["id"],
            "start_date": "2099-01-05",
            "base_salary_cents": 12_000_000,
            "approver_user_ids": [owner_id],
        }),
        201,
    )
    .await;
    let uri = format!("{base}/offers/{}", id(&offer));
    let pending = post(format!("{uri}/submit"), json!({}), 200).await;
    let decision = json!({
        "revision": pending["revision"],
        "recipient_tag": pending["recipient"]["tag"],
    });
    post(format!("{uri}/approve"), decision, 200).await;
    post(format!("{uri}/send"), json!({}), 200).await;
    let shared = post(format!("{uri}/share"), json!({}), 200).await;
    let token = shared["url"]
        .as_str()
        .and_then(|url| url.split_once("#token="))
        .expect("a link")
        .1
        .to_owned();

    for (presented, status) in [(token.clone(), 200), (format!("{token}x"), 400)] {
        let mut request = common::session_request("GET", "/v1/offers/current", None, None);
        request.headers_mut().insert(
            "authorization",
            axum::http::HeaderValue::from_str(&format!("Offer {presented}")).unwrap(),
        );
        ok(&common::send(&app.router, request).await, status);
    }
    drop(guard);

    let logs = logs.contents();
    assert!(
        logs.contains("/v1/offers/current"),
        "the subscriber captured the reads: {logs}"
    );
    assert!(!logs.contains(&token), "{logs}");
}
