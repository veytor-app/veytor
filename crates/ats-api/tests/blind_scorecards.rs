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
async fn interviewer_and_admin_sessions_and_panelist_keys_obey_blind_review() {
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
    let peer =
        testing::insert_user(&app.pool, org, "peer@example.test", OrgRole::Member, None).await;
    for user in [first, peer, other] {
        testing::insert_membership(&app.pool, org, user, unit, BusinessUnitRole::Interviewer).await;
    }
    let manager = testing::insert_user(
        &app.pool,
        org,
        "manager@example.test",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        org,
        manager,
        unit,
        BusinessUnitRole::HiringManager,
    )
    .await;
    let manager_cookie = session_for(&app.pool, org, manager).await;
    let owner_cookie = session_for(&app.pool, org, owner).await;
    let first_cookie = session_for(&app.pool, org, first).await;
    let second_cookie = session_for(&app.pool, org, second).await;
    let other_cookie = session_for(&app.pool, org, other).await;
    let peer_cookie = session_for(&app.pool, org, peer).await;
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
    ats_core::jobs::testing::set_job_status(
        &app.pool,
        ats_core::ids::JobId::from_uuid(fixture.job_id),
        ats_core::jobs::JobStatus::Open,
        at,
    )
    .await;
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
        Some(json!({"user_ids":[first, peer, second]})),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json()["panel"].as_array().unwrap().len(), 3);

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
    let stages = json!([fixture.interview_stage_id]);
    let applications = json!([fixture.application_id]);
    common::assert_pipeline_events(
        &app,
        org,
        unit,
        fixture.job_id,
        &owner_cookie,
        &[
            ("stages_changed", stages.clone(), json!([])),
            ("panel_changed", stages.clone(), applications.clone()),
            ("scorecards_changed", stages, applications),
        ],
    )
    .await;

    let peer_locked = call(&app.router, "GET", &scorecards, &peer_cookie, None).await;
    assert_eq!(peer_locked.status, 200, "{}", peer_locked.text);
    assert_eq!(peer_locked.json()["stages"][0]["locked"], true);
    assert!(!peer_locked.text.contains("peer-canary"));
    let peer_unlocked = call(
        &app.router,
        "POST",
        &submit,
        &peer_cookie,
        Some(body("peer-b-canary")),
    )
    .await;
    assert_eq!(peer_unlocked.status, 201, "{}", peer_unlocked.text);
    assert!(peer_unlocked.text.contains("peer-canary"));
    assert!(peer_unlocked.text.contains("peer-b-canary"));

    let locked = call(&app.router, "GET", &scorecards, &second_cookie, None).await;
    assert_eq!(locked.status, 200, "{}", locked.text);
    assert_eq!(locked.json()["stages"][0]["locked"], true);
    assert_eq!(
        locked.json()["stages"][0]["submissions"],
        Value::Array(vec![])
    );
    assert!(!locked.text.contains("peer-canary"));
    assert!(!locked.text.contains("peer-b-canary"));
    assert!(!locked.text.contains("strong_yes"));
    let export_uri = format!("{prefix}/candidates/{candidate}/export");
    let staff_export = call(&app.router, "POST", &export_uri, &second_cookie, None).await;
    assert_eq!(staff_export.status, 200, "{}", staff_export.text);
    assert!(!staff_export.text.contains("peer-canary"));
    assert_eq!(
        staff_export.json()["scorecards"]["omitted_stages"][0]["reason"],
        "blind_review_pending"
    );
    let (_, portal_token) = common::portal::insert_portal_session(
        &app.pool,
        org,
        unit,
        candidate,
        "scorecard@example.test",
        at,
    )
    .await;
    let portal_export = common::portal::portal_call(
        &app.router,
        "GET",
        "/v1/portal/export",
        portal_token.cookie_value(),
        None,
    )
    .await;
    assert_eq!(portal_export.status, 200, "{}", portal_export.text);
    let portal_content = portal_export.json()["scorecards"].to_string();
    assert!(portal_content.contains("peer-canary"));
    assert!(portal_content.contains("peer-b-canary"));
    assert!(!portal_content.contains(&first.to_string()));
    assert!(!portal_content.contains(&peer.to_string()));
    assert!(!portal_content.contains("interviewer"));

    let manager_response = call(&app.router, "GET", &scorecards, &manager_cookie, None).await;
    assert_eq!(manager_response.status, 200, "{}", manager_response.text);
    assert!(manager_response.text.contains("peer-canary"));
    assert!(manager_response.text.contains("peer-b-canary"));
    let late_join = call(
        &app.router,
        "PUT",
        &format!("{stage}/panel"),
        &owner_cookie,
        Some(json!({"user_ids":[first, peer, second, manager]})),
    )
    .await;
    assert_eq!(late_join.status, 409);
    assert_eq!(late_join.json()["detail"], "panel.already_readable");

    // The current board stage differs from the stage that owns the pending evaluation.
    let stages = call(
        &app.router,
        "GET",
        &format!("{prefix}/jobs/{}/stages", fixture.job_id),
        &owner_cookie,
        None,
    )
    .await;
    let stage_items = stages.json();
    let offer = stage_items["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stage| stage["default_key"] == "offer")
        .unwrap()["id"]
        .clone();
    let moved = call(
        &app.router,
        "POST",
        &format!(
            "{prefix}/applications/{}/move-stage",
            fixture.application_id
        ),
        &owner_cookie,
        Some(json!({"from_stage_id":fixture.applied_stage_id, "to_stage_id":offer, "expected_revision":0})),
    )
    .await;
    assert_eq!(moved.status, 200, "{}", moved.text);
    let board = call(
        &app.router,
        "GET",
        &format!("{prefix}/jobs/{}/pipeline", fixture.job_id),
        &owner_cookie,
        None,
    )
    .await;
    assert_eq!(board.status, 200, "{}", board.text);
    assert_eq!(
        board.json()["stages"][3]["items"][0]["scorecards"],
        json!({"requested":1,"submitted":2})
    );
    assert!(!board.text.contains("peer-canary"));

    let request_list = format!("{prefix}/scorecard-requests");
    for grant in [
        json!({"role":"admin"}),
        json!({"role":"recruiter","business_unit_id":unit}),
        json!({"role":"hiring_manager","business_unit_id":unit}),
        json!({"role":"interviewer","business_unit_id":unit}),
    ] {
        let key = call(&app.router, "POST", "/v1/api-keys", &second_cookie,
            Some(json!({"name":format!("Panelist {} key", grant["role"].as_str().unwrap()),"grant":grant}))).await;
        assert_eq!(key.status, 201);
        let key_body = key.json();
        let key = key_body["key"].as_str().unwrap();
        for (method, path, payload) in [
            ("GET", &scorecards, None),
            ("POST", &submit, Some(body("key-canary"))),
            ("GET", &request_list, None),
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
            assert_eq!(response.json()["type"], "urn:talvoro:problem:forbidden");
            assert!(!response.text.contains("peer-canary"));
        }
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
    let staff_export = call(&app.router, "POST", &export_uri, &second_cookie, None).await;
    assert_eq!(staff_export.status, 200, "{}", staff_export.text);
    assert!(staff_export.text.contains("peer-canary"));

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
    let next_template = format!(
        "{prefix}/jobs/{}/stages/{}/scorecard-template",
        fixture.job_id, fixture.applied_stage_id
    );
    let next_stage = format!(
        "{prefix}/applications/{}/stages/{}",
        fixture.application_id, fixture.applied_stage_id
    );
    let response = call(
        &app.router,
        "PUT",
        &next_template,
        &owner_cookie,
        Some(json!({"attributes":[{"id":attribute,"name":"Communication"}]})),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let response = call(
        &app.router,
        "PUT",
        &format!("{next_stage}/panel"),
        &owner_cookie,
        Some(json!({"user_ids":[first]})),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let next_submit = format!("{next_stage}/scorecard");
    let (left, right) = tokio::join!(
        call(
            &app.router,
            "POST",
            &next_submit,
            &first_cookie,
            Some(body("one"))
        ),
        call(
            &app.router,
            "POST",
            &next_submit,
            &first_cookie,
            Some(body("two"))
        ),
    );
    let mut statuses = [left.status.as_u16(), right.status.as_u16()];
    statuses.sort();
    assert_eq!(statuses, [201, 409]);
    let first_page = call(
        &app.router,
        "GET",
        &format!("{prefix}/scorecard-requests?status=submitted&limit=1"),
        &first_cookie,
        None,
    )
    .await;
    assert_eq!(first_page.status, 200, "{}", first_page.text);
    let first_page = first_page.json();
    let cursor = first_page["next_cursor"].as_str().unwrap();
    let second_page = call(
        &app.router,
        "GET",
        &format!("{prefix}/scorecard-requests?status=submitted&limit=1&cursor={cursor}"),
        &first_cookie,
        None,
    )
    .await;
    assert_eq!(second_page.status, 200, "{}", second_page.text);
    let second_page = second_page.json();
    assert_ne!(first_page["items"][0]["id"], second_page["items"][0]["id"]);
    assert!(second_page["next_cursor"].is_null());
    // A time PostgreSQL cannot hold reads as a cursor that does not decode.
    for at in [i64::MIN, -300_000_000_000_000_000_i64, -1, i64::MAX] {
        use base64::Engine as _;
        let mut bytes = at.to_be_bytes().to_vec();
        bytes.extend([7; 16]);
        let cursor = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let refused = call(
            &app.router,
            "GET",
            &format!("{prefix}/scorecard-requests?cursor={cursor}"),
            &first_cookie,
            None,
        )
        .await;
        assert_eq!(refused.status, 400, "{at}: {}", refused.text);
    }
    let other_requests = call(
        &app.router,
        "GET",
        &format!("{prefix}/scorecard-requests"),
        &other_cookie,
        None,
    )
    .await;
    assert_eq!(other_requests.status, 200, "{}", other_requests.text);
    assert_eq!(other_requests.json()["items"], json!([]));

    let audit = testing::snapshot(&app.pool, "audit_logs").await;
    let entries: Vec<Value> = audit
        .iter()
        .map(|entry| serde_json::from_str(entry).unwrap())
        .collect();
    let submitted: Vec<_> = entries
        .iter()
        .filter(|entry| entry["action"] == "scorecard.submitted")
        .collect();
    assert_eq!(submitted.len(), 4);
    for entry in submitted {
        let details = entry["details"].as_object().unwrap();
        assert_eq!(details.len(), 3);
        assert_eq!(details["application_id"], json!(fixture.application_id));
        for field in ["stage_id", "submission_id"] {
            assert!(Uuid::parse_str(details[field].as_str().unwrap()).is_ok());
        }
    }
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry["action"] == "scorecard.panel_changed")
            .count(),
        2
    );
    assert!(!audit.join("\n").contains("peer-canary"));
}
