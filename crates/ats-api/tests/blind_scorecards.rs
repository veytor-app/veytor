//! Scorecard content is available only to authenticated staff under the blind-review rule.

mod common;

use ats_core::auth::{OrgRole, permissions::BusinessUnitRole};
use ats_core::testing;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use uuid::Uuid;

use common::{AuthApp, call, from_peer, send, session_for};

#[tokio::test]
async fn two_staff_sessions_and_the_panelists_own_key_obey_blind_review() {
    let app = AuthApp::new().await;
    let (org, unit) = testing::create_organization(&app.pool, "scorecards-api").await;
    let owner =
        testing::insert_user(&app.pool, org, "owner@example.test", OrgRole::Owner, None).await;
    let first =
        testing::insert_user(&app.pool, org, "first@example.test", OrgRole::Member, None).await;
    let second =
        testing::insert_user(&app.pool, org, "second@example.test", OrgRole::Admin, None).await;
    let other =
        testing::insert_user(&app.pool, org, "other@example.test", OrgRole::Member, None).await;
    for user in [first, other] {
        testing::insert_membership(&app.pool, org, user, unit, BusinessUnitRole::Interviewer).await;
    }
    let owner_cookie = session_for(&app.pool, org, owner).await;
    let first_cookie = session_for(&app.pool, org, first).await;
    let second_cookie = session_for(&app.pool, org, second).await;
    let other_cookie = session_for(&app.pool, org, other).await;
    let at = common::start_time();
    let candidate = testing::insert_candidate(
        &app.pool,
        org,
        unit,
        owner,
        "Candidate",
        "candidate@example.test",
        at,
    )
    .await;
    let fixture =
        testing::pipeline::insert_application(&app.pool, org, unit, candidate, owner, at).await;
    let prefix = format!("/v1/business-units/{unit}");
    let template = format!(
        "{prefix}/jobs/{}/stages/{}/scorecard-template",
        fixture.job_id, fixture.interview_stage_id
    );
    let scorecards = format!(
        "{prefix}/applications/{}/scorecards",
        fixture.application_id
    );
    let stage = format!(
        "{prefix}/applications/{}/stages/{}",
        fixture.application_id, fixture.interview_stage_id
    );
    let attribute = Uuid::new_v4();
    let template_response = call(&app.router, "PUT", &template, &owner_cookie, Some(json!({
        "attributes": [{"id": attribute, "name": "Communication", "description": "", "criterion_id": null}]
    }))).await;
    assert_eq!(template_response.status, 200, "{}", template_response.text);
    let response = call(
        &app.router,
        "PUT",
        &format!("{stage}/panel"),
        &owner_cookie,
        Some(json!({"user_ids":[first, second]})),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json()["panel"].as_array().unwrap().len(), 2);

    let body = |note: &str| {
        json!({"ratings":[{"attribute_id":attribute,"rating":"yes", "note":note}],
        "recommendation":"strong_yes", "notes":note})
    };
    let submit = format!("{stage}/scorecard");
    let first_response = call(
        &app.router,
        "POST",
        &submit,
        &first_cookie,
        Some(body("peer-canary")),
    )
    .await;
    assert_eq!(first_response.status, 201, "{}", first_response.text);

    let locked = call(&app.router, "GET", &scorecards, &second_cookie, None).await;
    assert_eq!(locked.status, 200, "{}", locked.text);
    assert_eq!(locked.json()["stages"][0]["locked"], true);
    assert_eq!(
        locked.json()["stages"][0]["submissions"],
        Value::Array(vec![])
    );
    assert!(!locked.text.contains("peer-canary"));
    assert!(!locked.text.contains("strong_yes"));

    let key = call(
        &app.router,
        "POST",
        "/v1/api-keys",
        &second_cookie,
        Some(json!({"name":"Panelist admin key","grant":{"role":"admin"}})),
    )
    .await;
    assert_eq!(key.status, 201);
    let key_body = key.json();
    let key = key_body["key"].as_str().unwrap();
    for (method, path, payload) in [
        ("GET", &scorecards, None),
        ("POST", &submit, Some(body("key-canary"))),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(payload.map_or_else(Body::empty, |payload| Body::from(payload.to_string())))
            .unwrap();
        let response = send(&app.router, from_peer(request, "192.0.2.1")).await;
        assert_eq!(response.status, 403, "{}", response.text);
        assert!(!response.text.contains("peer-canary"));
    }

    let requested = call(
        &app.router,
        "GET",
        &format!("{prefix}/scorecard-requests?status=requested"),
        &second_cookie,
        None,
    )
    .await;
    assert_eq!(requested.status, 200, "{}", requested.text);
    assert_eq!(requested.json()["items"].as_array().unwrap().len(), 1);
    let absent = call(&app.router, "GET", &scorecards, &other_cookie, None).await;
    assert_eq!(absent.status, 404);
    let not_panelist = call(
        &app.router,
        "POST",
        &submit,
        &other_cookie,
        Some(body("other-canary")),
    )
    .await;
    assert_eq!(not_panelist.status, 403);
    assert_eq!(
        not_panelist.json()["type"],
        "urn:talvoro:problem:not-a-panelist"
    );

    let unlocked = call(
        &app.router,
        "POST",
        &submit,
        &second_cookie,
        Some(body("own-canary")),
    )
    .await;
    assert_eq!(unlocked.status, 201, "{}", unlocked.text);
    assert!(unlocked.text.contains("peer-canary"));
    assert!(unlocked.text.contains("own-canary"));
    let repeated = call(
        &app.router,
        "POST",
        &submit,
        &second_cookie,
        Some(body("repeat")),
    )
    .await;
    assert_eq!(repeated.status, 409);
    assert_eq!(
        repeated.json()["type"],
        "urn:talvoro:problem:scorecard-already-submitted"
    );
}
