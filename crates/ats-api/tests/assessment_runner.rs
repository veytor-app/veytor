//! Public runner authentication and cache policy (§7.5).

mod common;

use ats_api::app::{LayerConfig, router};
use ats_core::assessments::credential::AssessmentLinkKey;
use ats_core::testing;
use axum::body::Body;
use axum::http::{Request, header};
use common::{from_peer, send};

const CURRENT: &str = "/v1/assessments/current";

#[tokio::test]
async fn sharing_a_new_link_ends_the_old_one_and_preserves_the_started_deadline() {
    use ats_core::auth::OrgRole;
    use serde_json::json;

    let mut app = common::AuthApp::new().await;
    let (org, unit) = testing::create_organization(&app.pool, "assessment-share").await;
    let actor =
        testing::insert_user(&app.pool, org, "owner@example.test", OrgRole::Owner, None).await;
    let session = common::session_for(&app.pool, org, actor).await;
    let at = common::start_time();
    let candidate = testing::insert_candidate(
        &app.pool,
        org,
        unit,
        actor,
        "Candidate",
        "person@example.test",
        at,
    )
    .await;
    let application =
        testing::pipeline::insert_application(&app.pool, org, unit, candidate, actor, at).await;
    let prefix = format!("/v1/business-units/{unit}");
    let staff = |method: &'static str, path: String, body: Option<&serde_json::Value>| {
        let request =
            common::session_request(method, &format!("{prefix}{path}"), Some(&session), body);
        send(&app.router, request)
    };
    let template = staff(
        "POST",
        "/assessment-templates".into(),
        Some(&json!({
            "kind": "disc", "title": "DISC", "time_limit_minutes": 20
        })),
    )
    .await;
    assert_eq!(template.status, 201);
    let path = format!("/applications/{}/assessments", application.application_id);
    let body = json!({"template_id":template.json()["id"]});
    assert_eq!(staff("POST", path.clone(), Some(&body)).await.status, 503);
    app.configure_scheduling(|mut state| {
        state.assessment_link_key =
            Some(AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap());
        state
    });
    let staff = |method: &'static str, path: String, body: Option<&serde_json::Value>| {
        let request =
            common::session_request(method, &format!("{prefix}{path}"), Some(&session), body);
        send(&app.router, request)
    };
    let sent = staff("POST", path.clone(), Some(&body)).await;
    assert_eq!(sent.status, 201);
    assert_eq!(staff("POST", path, Some(&body)).await.status, 409);
    let id = sent.json()["id"].as_str().unwrap().to_owned();
    let share = || staff("POST", format!("/assessment-submissions/{id}/share"), None);
    let first = share().await;
    assert_eq!(first.status, 200);
    let url = first.json()["url"].as_str().unwrap().to_owned();
    let token = url.split_once("/assessments/open#token=").unwrap().1;
    let runner =
        |method: &'static str, suffix: &str, token: &str, body: Option<&serde_json::Value>| {
            let mut request =
                common::session_request(method, &format!("{CURRENT}{suffix}"), None, body);
            request.headers_mut().insert(
                header::AUTHORIZATION,
                format!("Assessment {token}").parse().unwrap(),
            );
            send(&app.router, request)
        };
    let before = runner("GET", "", token, None).await.json();
    assert!(before.get("items").is_none() && before.get("answers").is_none());
    let notice = json!({"notice_version": before["notice"]["version"], "notice_sha256": before["notice"]["sha256"]});
    let stale = runner(
        "POST",
        "/start",
        token,
        Some(&json!({"notice_version":1,"notice_sha256":"0".repeat(64)})),
    )
    .await;
    assert_eq!(stale.status, 409);
    assert_eq!(stale.json()["notice"], before["notice"]);
    let started = runner("POST", "/start", token, Some(&notice)).await;
    assert_eq!(started.status, 200);
    assert_eq!(started.json()["items"].as_array().unwrap().len(), 24);
    let start_body = started.json();
    let block = &start_body["items"][0];
    let answer_path = format!("/answers/{}", block["id"].as_str().unwrap());
    let answer =
        json!({"revision": 2, "most": block["statements"][0], "least": block["statements"][1]});
    let saved = runner("PUT", &answer_path, token, Some(&answer)).await;
    assert_eq!(saved.status, 200);
    assert_eq!(saved.json()["revision"], 2);
    let second = share().await.json();
    let next = second["url"]
        .as_str()
        .unwrap()
        .split_once("#token=")
        .unwrap()
        .1;
    assert_eq!(runner("GET", "", token, None).await.status, 401);
    let resumed = runner("GET", "", next, None).await;
    assert_eq!(resumed.status, 200);
    assert_eq!(resumed.json()["deadline_at"], started.json()["deadline_at"]);
    let detail = staff("GET", format!("/assessment-submissions/{id}"), None).await;
    assert_eq!(detail.status, 200);
    assert_eq!(detail.json()["questions"][0]["answer"], answer);
    assert_eq!(
        resumed.json()["answers"][block["id"].as_str().unwrap()],
        answer
    );
    assert!(!detail.text.contains(token) && !detail.text.contains(next));
    let archive = format!(
        "/assessment-templates/{}/archive",
        template.json()["id"].as_str().unwrap()
    );
    assert_eq!(staff("POST", archive, None).await.status, 200);
    let cancel = format!("/assessment-submissions/{id}/cancel");
    assert_eq!(staff("POST", cancel, None).await.status, 200);
    let send = format!("/applications/{}/assessments", application.application_id);
    let refused = staff("POST", send, Some(&body)).await;
    assert_eq!(refused.status, 409);
    assert_eq!(
        refused.json()["type"],
        "urn:talvoro:problem:template-archived"
    );
}

#[test]
fn runner_contract_declares_retry_headers_and_problem_responses() {
    let document: serde_json::Value = serde_json::from_str(&ats_api::openapi::to_json()).unwrap();
    for (method, path) in [
        ("get", ""),
        ("get", "/submit-status"),
        ("post", "/start"),
        ("put", "/answers/{item_id}"),
        ("post", "/submit"),
    ] {
        let operation = &document["paths"][format!("{CURRENT}{path}")][method];
        for status in ["401", "429", "503"] {
            let response = &operation["responses"][status];
            assert_eq!(
                response["content"]["application/problem+json"]["schema"]["$ref"],
                "#/components/schemas/ProblemDetails"
            );
            if status != "401" {
                assert!(response["headers"]["Retry-After"].is_object());
            }
        }
    }
}

#[tokio::test]
async fn missing_key_refuses_every_operation_before_database_access() {
    let state = common::state(common::unreachable_pool()).with_auth(ats_api::app::AuthConfig {
        public_origin: Some(common::ORIGIN.to_owned()),
        sessions: Default::default(),
        trusted_proxies: Vec::new(),
    });
    let app = router(state, LayerConfig::default());
    for (method, path) in [
        ("GET", ""),
        ("GET", "/submit-status"),
        ("POST", "/start"),
        ("PUT", "/answers/b01"),
        ("POST", "/submit"),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(format!("{CURRENT}{path}"))
            .header(header::ORIGIN, common::ORIGIN)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, "Assessment invalid")
            .body(Body::from("{}"))
            .unwrap();
        let response = send(&app, from_peer(request, "203.0.113.1")).await;
        assert_eq!(response.status, 503, "{method} {path}");
        assert_eq!(response.content_type(), "application/problem+json");
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:service-unavailable"
        );
        assert_eq!(response.headers[header::CACHE_CONTROL], "private, no-store");
        assert!(
            response.headers[header::RETRY_AFTER]
                .to_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                > 0
        );
    }
}

#[tokio::test]
async fn malformed_and_unknown_credentials_have_one_response() {
    let mut app = common::AuthApp::new().await;
    let key = AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap();
    let unknown = format!("Assessment {}", key.issue(uuid::Uuid::new_v4(), 1));
    app.configure_scheduling(|mut state| {
        state.assessment_link_key = Some(key);
        state
    });
    for path in [CURRENT, "/v1/assessments/current/submit-status"] {
        let mut expected = None;
        for credential in [
            None,
            Some("Bearer invalid"),
            Some("Assessment invalid"),
            Some(unknown.as_str()),
        ] {
            let mut request = Request::get(path);
            if let Some(value) = credential {
                request = request.header(header::AUTHORIZATION, value);
            }
            let request = from_peer(request.body(Body::empty()).unwrap(), "203.0.113.1");
            let response = send(&app.router, request).await;
            assert_eq!(response.status, 401);
            assert_eq!(response.headers[header::CACHE_CONTROL], "private, no-store");
            let mut body = response.json();
            assert_eq!(body["type"], "urn:talvoro:problem:invalid-token");
            body.as_object_mut().unwrap().remove("trace_id");
            assert_eq!(expected.get_or_insert_with(|| body.clone()), &body);
        }
    }
}
