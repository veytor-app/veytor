//! Public runner authentication and cache policy (§7.5).

mod common;

use ats_api::app::{LayerConfig, router};
use ats_core::assessments::credential::AssessmentLinkKey;
use ats_core::testing;
use axum::body::Body;
use axum::http::{Request, header};
use common::{from_peer, send};

const CURRENT: &str = "/v1/assessments/current";

async fn runner(
    router: &axum::Router,
    method: &str,
    suffix: &str,
    token: &str,
    body: Option<&serde_json::Value>,
) -> common::TestResponse {
    let mut request = common::session_request(method, &format!("{CURRENT}{suffix}"), None, body);
    request.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Assessment {token}").parse().unwrap(),
    );
    let response = send(router, request).await;
    assert_eq!(response.headers[header::CACHE_CONTROL], "private, no-store");
    assert!(!response.text.contains(token));
    response
}

async fn fixture() -> (
    common::AuthApp,
    ats_core::ids::OrganizationId,
    ats_core::ids::BusinessUnitId,
    String,
    testing::pipeline::PipelineApplicationFixture,
) {
    use ats_core::auth::OrgRole;
    let app = common::AuthApp::new().await;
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
    (app, org, unit, session, application)
}

fn enable_links(app: &mut common::AuthApp) {
    app.configure_scheduling(|mut state| {
        state.assessment_link_key =
            Some(AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap());
        state
    });
}

#[tokio::test]
async fn sharing_a_new_link_ends_the_old_one_and_preserves_the_started_deadline() {
    use serde_json::json;

    let logs = common::CapturedLogs::default();
    let _capture = logs.install();
    let (mut app, _, unit, session, application) = fixture().await;
    let prefix = format!("/v1/business-units/{unit}");
    let requests = |router: axum::Router| {
        let prefix = &prefix;
        let session = &session;
        move |method: &'static str, path: String, body: Option<&serde_json::Value>| {
            let request =
                common::session_request(method, &format!("{prefix}{path}"), Some(session), body);
            let router = router.clone();
            async move { send(&router, request).await }
        }
    };
    let staff = requests(app.router.clone());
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
    let empty = json!({});
    for (route, input) in [
        (path.clone(), Some(&body)),
        (
            format!("/assessment-submissions/{}/share", uuid::Uuid::nil()),
            None,
        ),
        (
            format!("/assessment-submissions/{}/resend", uuid::Uuid::nil()),
            Some(&empty),
        ),
    ] {
        let unavailable = staff("POST", route, input).await;
        assert_eq!(unavailable.status, 503);
        assert_eq!(
            unavailable.headers[header::CACHE_CONTROL],
            "private, no-store"
        );
        assert!(unavailable.headers.contains_key(header::RETRY_AFTER));
    }
    enable_links(&mut app);
    let staff = requests(app.router.clone());
    let sent = staff("POST", path.clone(), Some(&body)).await;
    assert_eq!(sent.status, 201);
    let duplicate = staff("POST", path.clone(), Some(&body)).await;
    assert_eq!(duplicate.status, 409);
    let id = sent.json()["id"].as_str().unwrap().to_owned();
    let share = || staff("POST", format!("/assessment-submissions/{id}/share"), None);
    let first = share().await;
    assert_eq!(first.status, 200);
    let url = first.json()["url"].as_str().unwrap().to_owned();
    let token = url.split_once("/assessments/open#token=").unwrap().1;
    assert_eq!(first.headers[header::CACHE_CONTROL], "no-store");
    assert!(!sent.text.contains(token));
    let before = runner(&app.router, "GET", "", token, None).await.json();
    assert!(before.get("items").is_none() && before.get("answers").is_none());
    let notice = json!({"notice_version": before["notice"]["version"], "notice_sha256": before["notice"]["sha256"]});
    let stale = runner(
        &app.router,
        "POST",
        "/start",
        token,
        Some(&json!({"notice_version":1,"notice_sha256":"0".repeat(64)})),
    )
    .await;
    assert_eq!(stale.status, 409);
    assert_eq!(stale.json()["notice"], before["notice"]);
    let started = runner(&app.router, "POST", "/start", token, Some(&notice)).await;
    assert_eq!(started.status, 200);
    assert_eq!(started.json()["items"].as_array().unwrap().len(), 24);
    let start_body = started.json();
    let block = &start_body["items"][0];
    let answer_path = format!("/answers/{}", block["id"].as_str().unwrap());
    let answer =
        json!({"revision": 2, "most": block["statements"][0], "least": block["statements"][1]});
    let saved = runner(&app.router, "PUT", &answer_path, token, Some(&answer)).await;
    assert_eq!(saved.status, 200);
    assert_eq!(saved.json()["revision"], 2);
    let second = share().await.json();
    let next = second["url"]
        .as_str()
        .unwrap()
        .split_once("#token=")
        .unwrap()
        .1;
    assert_eq!(
        runner(&app.router, "GET", "", token, None).await.status,
        401
    );
    let resumed = runner(&app.router, "GET", "", next, None).await;
    assert_eq!(resumed.status, 200);
    assert_eq!(resumed.json()["deadline_at"], started.json()["deadline_at"]);
    let detail = staff("GET", format!("/assessment-submissions/{id}"), None).await;
    assert_eq!(detail.status, 200);
    assert_eq!(detail.json()["questions"][0]["answer"], answer);
    assert_eq!(
        resumed.json()["answers"][block["id"].as_str().unwrap()],
        answer
    );
    let list = staff("GET", path, None).await;
    assert_eq!(list.status, 200);
    for response in [&sent, &duplicate, &detail, &list] {
        assert!(!response.text.contains(token) && !response.text.contains(next));
    }
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename FROM pg_catalog.pg_tables WHERE schemaname = 'public'",
    )
    .fetch_all(&app.pool)
    .await
    .unwrap();
    for table in tables {
        for row in testing::snapshot(&app.pool, &table).await {
            assert!(!row.contains(token) && !row.contains(next), "{table}");
        }
    }
    for table in ["task", "task_schedule", "task_queue"] {
        let rows: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT row_to_json(t)::text FROM underway.{table} t"
        ))
        .fetch_all(&app.pool)
        .await
        .unwrap();
        assert!(
            rows.iter()
                .all(|row| !row.contains(token) && !row.contains(next)),
            "{table}"
        );
    }
    let stale_save = runner(
        &app.router,
        "PUT",
        &answer_path,
        next,
        Some(&json!({
            "revision": 1, "most": block["statements"][1], "least": block["statements"][0]
        })),
    )
    .await;
    assert_eq!(stale_save.status, 200);
    assert_eq!(stale_save.json()["revision"], 2);
    for _ in 0..12 {
        let status = runner(&app.router, "GET", "/submit-status", next, None).await;
        assert_eq!(status.status, 200);
    }
    let limited = runner(&app.router, "GET", "/submit-status", next, None).await;
    assert_eq!(limited.status, 429);
    assert!(
        limited.headers[header::RETRY_AFTER]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            > 0
    );
    assert_eq!(runner(&app.router, "GET", "", next, None).await.status, 200);

    // Restart with a different key while the submission is still started.
    app.configure_scheduling(|mut state| {
        state.assessment_link_key =
            Some(AssessmentLinkKey::parse(testing::TEST_SCHEDULING_LINK_KEY).unwrap());
        state
    });
    let staff = requests(app.router.clone());
    let rejected = runner(&app.router, "GET", "", next, None).await;
    assert_eq!(rejected.status, 401);
    assert_eq!(rejected.json()["type"], "urn:talvoro:problem:invalid-token");
    let unchanged = staff("GET", format!("/assessment-submissions/{id}"), None).await;
    assert_eq!(unchanged.status, 200);
    assert_eq!(
        unchanged.json()["invitation_email"],
        detail.json()["invitation_email"]
    );
    assert_eq!(
        unchanged.json()["link_version"],
        detail.json()["link_version"]
    );
    let replacement = staff("POST", format!("/assessment-submissions/{id}/share"), None).await;
    assert_eq!(replacement.status, 200);
    let replacement = replacement.json();
    let fresh = replacement["url"]
        .as_str()
        .unwrap()
        .split_once("#token=")
        .unwrap()
        .1;
    let resumed = runner(&app.router, "GET", "", fresh, None).await;
    assert_eq!(resumed.status, 200);
    assert_eq!(resumed.json()["deadline_at"], started.json()["deadline_at"]);
    assert_eq!(
        resumed.json()["answers"][block["id"].as_str().unwrap()],
        answer
    );
    let archive = format!(
        "/assessment-templates/{}/archive",
        template.json()["id"].as_str().unwrap()
    );
    assert_eq!(staff("POST", archive, None).await.status, 200);
    let cancel = format!("/assessment-submissions/{id}/cancel");
    assert_eq!(staff("POST", cancel, None).await.status, 200);
    assert_eq!(
        runner(&app.router, "GET", "", fresh, None).await.status,
        401
    );
    assert_eq!(runner(&app.router, "GET", "", next, None).await.status, 401);
    let captured = logs.contents();
    assert!(!captured.contains(token) && !captured.contains(next));
    assert!(!captured.contains(fresh));
    let send = format!("/applications/{}/assessments", application.application_id);
    let refused = staff("POST", send, Some(&body)).await;
    assert_eq!(refused.status, 409);
    assert_eq!(
        refused.json()["type"],
        "urn:talvoro:problem:template-archived"
    );
}

// Preserve the response bytes, including field ordering, while fixing sampled values.
fn fixed_bytes(response: &common::TestResponse) -> String {
    let mut text = response.text.clone();
    let body = response.json();
    for field in [
        "server_now",
        "started_at",
        "deadline_at",
        "expires_at",
        "saved_at",
        "trace_id",
    ] {
        if let Some(value) = body[field].as_str() {
            text = text.replace(value, &format!("<{field}>"));
        }
    }
    text
}

#[tokio::test]
async fn scoring_settings_do_not_change_live_runner_bytes() {
    use serde_json::json;

    let (mut app, org, unit, session, first) = fixture().await;
    enable_links(&mut app);
    let actor = testing::insert_user(
        &app.pool,
        org,
        "second@example.test",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    let second = testing::pipeline::insert_application(
        &app.pool,
        org,
        unit,
        first.candidate_id,
        actor,
        common::start_time(),
    )
    .await;
    let staff = |path: String, body: Option<&serde_json::Value>| {
        let request = common::session_request(
            "POST",
            &format!("/v1/business-units/{unit}{path}"),
            Some(&session),
            body,
        );
        send(&app.router, request)
    };
    let template = staff(
        "/assessment-templates".into(),
        Some(&json!({
            "kind":"questionnaire", "title":"Sample", "time_limit_minutes":20,
            "questions":[{"type":"single_choice", "prompt":"Choose one", "points":10,
                "options":[{"label":"First","correct":true},{"label":"Second"}]}]
        })),
    )
    .await;
    assert_eq!(template.status, 201, "{}", template.text);
    let mut responses = Vec::new();
    for (index, application) in [first, second].into_iter().enumerate() {
        let mut settings = json!({"template_id":template.json()["id"]});
        if index == 1 {
            settings["passing_score"] = json!(80);
            settings["advance_to_stage_id"] = json!(application.interview_stage_id);
        }
        let sent = staff(
            format!("/applications/{}/assessments", application.application_id),
            Some(&settings),
        )
        .await;
        assert_eq!(sent.status, 201, "{}", sent.text);
        let id: uuid::Uuid = serde_json::from_value(sent.json()["id"].clone()).unwrap();
        if index == 1 {
            // Keep the public item IDs and labels fixed while changing the private snapshot.
            let mut tx = testing::tenant_tx(&app.pool, org).await;
            testing::try_execute(&mut tx, "UPDATE assessment_submissions SET template_snapshot =
                jsonb_set(jsonb_set(jsonb_set(template_snapshot, '{questions,0,options,0,correct}', 'false'),
                '{questions,0,options,1,correct}', 'true'), '{questions,0,points}', '5')
                WHERE organization_id=$1 AND id=$2", org.as_uuid(), id).await.unwrap();
            tx.commit().await.unwrap();
        }
        let shared = staff(format!("/assessment-submissions/{id}/share"), None).await;
        assert_eq!(shared.status, 200);
        let link = shared.json();
        let token = link["url"]
            .as_str()
            .unwrap()
            .split_once("#token=")
            .unwrap()
            .1;
        let invitation = runner(&app.router, "GET", "", token, None).await;
        let notice = invitation.json()["notice"].clone();
        let stale = json!({"notice_version":1, "notice_sha256":"0".repeat(64)});
        let conflict = runner(&app.router, "POST", "/start", token, Some(&stale)).await;
        assert_eq!(conflict.status, 409);
        let input = json!({"notice_version":notice["version"], "notice_sha256":notice["sha256"]});
        let started = runner(&app.router, "POST", "/start", token, Some(&input)).await;
        assert_eq!(started.status, 200);
        let body = started.json();
        let item = &body["items"][0];
        let answer = json!({"revision":1, "option_id":item["options"][0]["id"]});
        let path = format!("/answers/{}", item["id"].as_str().unwrap());
        let saved = runner(&app.router, "PUT", &path, token, Some(&answer)).await;
        let resumed = runner(&app.router, "GET", "", token, None).await;
        let submitted = runner(&app.router, "POST", "/submit", token, Some(&json!({}))).await;
        let final_read = runner(&app.router, "GET", "", token, None).await;
        let status = runner(&app.router, "GET", "/submit-status", token, None).await;
        let repeat = runner(&app.router, "POST", "/submit", token, Some(&json!({}))).await;
        assert_eq!(repeat.status, 409);
        for response in [
            &invitation,
            &started,
            &saved,
            &resumed,
            &submitted,
            &final_read,
            &status,
        ] {
            assert_eq!(response.status, 200, "{}", response.text);
        }
        for response in [&submitted, &final_read, &status] {
            let body = response.json();
            assert_eq!(body["status"], "submitted");
            assert!(body.get("answers").is_none() && body.get("items").is_none());
        }
        responses.push(
            [
                invitation, conflict, started, saved, resumed, submitted, final_read, status,
                repeat,
            ]
            .each_ref()
            .map(fixed_bytes),
        );
    }
    assert_eq!(responses[0], responses[1]);
}

#[tokio::test]
async fn all_invalid_issuances_have_one_public_response() {
    use ats_core::privacy::erasure::{Erasure, Requester};
    use ats_core::privacy::registry::CandidateRef;
    use serde_json::json;

    let (mut app, org, unit, session, application) = fixture().await;
    enable_links(&mut app);
    let key = AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap();
    let prefix = format!("/v1/business-units/{unit}");
    let staff = |path: String, body: Option<&serde_json::Value>| {
        let request =
            common::session_request("POST", &format!("{prefix}{path}"), Some(&session), body);
        send(&app.router, request)
    };
    let template = staff(
        "/assessment-templates".into(),
        Some(&json!({"kind":"disc","title":"DISC"})),
    )
    .await;
    assert_eq!(template.status, 201);
    let settings = json!({"template_id":template.json()["id"]});
    let issue = || async {
        let sent = staff(
            format!("/applications/{}/assessments", application.application_id),
            Some(&settings),
        )
        .await;
        assert_eq!(sent.status, 201, "{}", sent.text);
        serde_json::from_value::<uuid::Uuid>(sent.json()["id"].clone()).unwrap()
    };
    let invalid = |case: &'static str, token: String| {
        let router = &app.router;
        async move {
            let response = runner(router, "GET", "", &token, None).await;
            assert_eq!(response.status, 401, "{case}");
            assert_eq!(response.json()["type"], "urn:talvoro:problem:invalid-token");
            fixed_bytes(&response)
        }
    };
    let expected = invalid("unknown", key.issue(uuid::Uuid::new_v4(), 1)).await;
    assert_eq!(invalid("malformed", "malformed".into()).await, expected);
    let id = issue().await;
    let resend = staff(
        format!("/assessment-submissions/{id}/resend"),
        Some(&json!({})),
    )
    .await;
    assert_eq!(resend.status, 200);
    assert_eq!(invalid("older", key.issue(id, 1)).await, expected);
    let cancelled = staff(format!("/assessment-submissions/{id}/cancel"), None).await;
    assert_eq!(cancelled.status, 200);
    assert_eq!(invalid("cancelled", key.issue(id, 2)).await, expected);

    let id = issue().await;
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    testing::try_execute(
        &mut tx,
        "UPDATE assessment_submissions
        SET created_at=clock_timestamp()-interval '1 day', expires_at=clock_timestamp()
        WHERE organization_id=$1 AND id=$2",
        org.as_uuid(),
        id,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(invalid("expired", key.issue(id, 1)).await, expected);
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    testing::try_execute(
        &mut tx,
        "UPDATE assessment_submissions SET expires_at=clock_timestamp()+interval '7 days'
        WHERE organization_id=$1 AND id=$2",
        org.as_uuid(),
        id,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    for email in ["changed@example.test", "person@example.test"] {
        let mut tx = testing::tenant_tx(&app.pool, org).await;
        let mut fields =
            ats_core::repo::candidates::get_for_update(&mut tx, unit, application.candidate_id)
                .await
                .unwrap()
                .unwrap()
                .fields()
                .unwrap();
        fields.email = Some(email.into());
        ats_core::repo::candidates::update_dated(
            &mut tx,
            &testing::digest_keys(),
            unit,
            application.candidate_id,
            &fields,
            None,
            jiff::Timestamp::now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(invalid("corrected", key.issue(id, 1)).await, expected);
    }
    let renewed = staff(
        format!("/assessment-submissions/{id}/resend"),
        Some(&json!({})),
    )
    .await;
    assert_eq!(renewed.status, 200);
    let current = key.issue(id, renewed.json()["link_version"].as_i64().unwrap() as i32);
    assert_eq!(
        runner(&app.router, "GET", "", &current, None).await.status,
        200
    );
    let erasure = Erasure::new(app.pool.clone(), testing::digest_keys());
    erasure.prepare().await.unwrap();
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    let actor = testing::insert_user(
        &app.pool,
        org,
        "eraser@example.test",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    let mut reference = CandidateRef {
        business_unit_id: unit,
        candidate_id: application.candidate_id,
        at: jiff::Timestamp::now(),
    };
    let mut receipt = erasure
        .erase(&mut tx, &reference, Requester::Staff(actor), None)
        .await
        .unwrap();
    if let Some(due) = receipt.execute_after {
        // Let the legal hold expire before testing the erased credential.
        reference.at = due;
        receipt = erasure
            .erase(&mut tx, &reference, Requester::Staff(actor), None)
            .await
            .unwrap();
    }
    assert!(receipt.erased_at.is_some());
    tx.commit().await.unwrap();
    assert_eq!(invalid("erased", current).await, expected);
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

#[tokio::test]
async fn assessment_stage_journey_uses_emailed_links_and_masks_live_history() {
    use ats_core::assessments::{delivery, jobs::Producer};
    use ats_core::auth::{OrgRole, permissions::BusinessUnitRole};
    use ats_core::email::RecordingEmailSender;
    use ats_core::queue::{AssessmentInvitation, QueueHandler};
    use ats_workers::stage_entry::{ProtectedStageEntryHandler, StageEntrySettings};
    use serde_json::{Value, json};
    use std::{sync::Arc, time::Duration};
    use uuid::Uuid;

    let (mut app, org, unit, session, first) = fixture().await;
    enable_links(&mut app);
    let job = first.job_id;
    let second = Uuid::new_v4();
    let actor =
        testing::insert_user(&app.pool, org, "staff@example.test", OrgRole::Owner, None).await;
    let candidate = testing::insert_candidate(
        &app.pool,
        org,
        unit,
        actor,
        "Second Candidate",
        "second@example.test",
        common::start_time(),
    )
    .await;
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    testing::execute_plain(&mut tx, &format!(
        "UPDATE jobs SET status='open',opened_at=now(),approved_title=title WHERE organization_id='{org}' AND id='{job}'"
    )).await;
    testing::execute_plain(&mut tx, &format!(
        "INSERT INTO applications (id,organization_id,business_unit_id,job_id,candidate_id,current_stage_id,stage_entered_at,source,created_by,created_at,updated_at)
         SELECT '{second}',organization_id,business_unit_id,job_id,'{candidate}',current_stage_id,stage_entered_at,source,created_by,created_at,updated_at
         FROM applications WHERE organization_id='{org}' AND id='{}'", first.application_id
    )).await;
    testing::execute_plain(&mut tx, &format!(
        "INSERT INTO stage_transitions (id,organization_id,business_unit_id,job_id,application_id,to_stage_id,moved_by,moved_at)
         SELECT gen_random_uuid(),organization_id,business_unit_id,job_id,'{second}',to_stage_id,moved_by,moved_at
         FROM stage_transitions WHERE organization_id='{org}' AND id='{}'", first.transition_id
    )).await;
    tx.commit().await.unwrap();

    let prefix = format!("/v1/business-units/{unit}");
    let staff = |method: &'static str, path: String, body: Option<Value>| {
        let request = common::session_request(
            method,
            &format!("{prefix}{path}"),
            Some(&session),
            body.as_ref(),
        );
        send(&app.router, request)
    };
    let questions: Vec<_> = (0..5)
        .map(|i| {
            json!({
                "type":"single_choice", "prompt":format!("Question {i}"), "points":1,
                "options":[{"label":"First","correct":true},{"label":"Second"}]
            })
        })
        .collect();
    let template = staff("POST", "/assessment-templates".into(), Some(json!({
        "kind":"technical", "title":"Technical test", "time_limit_minutes":20, "questions":questions
    }))).await;
    assert_eq!(template.status, 201, "{}", template.text);
    let stages = staff("GET", format!("/jobs/{job}/stages"), None)
        .await
        .json();
    let test_stage = &stages["items"][1]["id"];
    let interview = first.interview_stage_id;
    let patch = staff(
        "PATCH",
        format!("/jobs/{job}/stages/{}", test_stage.as_str().unwrap()),
        Some(json!({
            "name":"Technical test", "entry_automations":[{"type":"send_assessment",
            "template_id":template.json()["id"],"passing_score":70,"advance_to_stage_id":interview}]
        })),
    )
    .await;
    assert_eq!(patch.status, 200, "{}", patch.text);
    let patch = staff("PATCH", format!("/jobs/{job}/stages/{interview}"), Some(json!({
        "entry_automations":[{"type":"send_candidate_email","subject":"Interview","body":"Welcome to the interview."}]
    }))).await;
    assert_eq!(patch.status, 200, "{}", patch.text);

    let sender = Arc::new(RecordingEmailSender::new());
    let worker = ProtectedStageEntryHandler::new(
        app.pool.clone(),
        StageEntrySettings {
            assessments: Some(Arc::new(Producer::build(app.pool.clone()).await.unwrap())),
            sender: Some(sender.clone()),
            clock: app.clock.clone(),
            public_origin: Some(common::ORIGIN.into()),
            lock_timeout: Duration::from_secs(10),
            send_deadline: Duration::from_secs(5),
        },
    );
    let key = AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap();
    let route = delivery::Route::for_test("test", "sender@example.test", sender.clone());
    let invitation = delivery::Delivery {
        pool: &app.pool,
        key: Some(&key),
        origin: common::ORIGIN,
        route: &route,
    };
    for (application, correct, expected, stage) in [
        (first.application_id, 4, "advanced", json!(interview)),
        (second, 3, "not_passed", test_stage.clone()),
    ] {
        let path = format!("/applications/{application}");
        let moved = staff("POST", format!("{path}/move-stage"), Some(json!({
            "from_stage_id":first.applied_stage_id,"to_stage_id":test_stage,"expected_revision":0
        }))).await;
        assert_eq!(moved.status, 200, "{}", moved.text);
        let transition = moved.json()["history"][0]["id"].clone();
        let entry = json!({"organization_id":org,"transition_id":transition});
        assert!(worker.handle(&entry).await.unwrap());
        assert!(worker.handle(&entry).await.unwrap());
        let list = staff("GET", format!("{path}/assessments"), None)
            .await
            .json();
        let rows = list["items"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        let id = rows[0]["id"].as_str().unwrap();
        let issuance = &moved.json()["automation_runs"][0];
        assert_eq!(
            rows[0]["invited_by"],
            json!({"kind":"automation","id":issuance["id"]})
        );
        let jobs = testing::system_scalar(&app.pool, &format!(
            "SELECT json_agg(input->'step_input')::text FROM underway.task WHERE task_queue_name='assessments.invitation_email'
             AND input->'step_input'->>'submission_id'='{id}'"
        )).await.unwrap();
        let [job]: [AssessmentInvitation; 1] = serde_json::from_str(&jobs).unwrap();
        assert_eq!(
            invitation.deliver(job).await.unwrap(),
            delivery::Outcome::Sent
        );
        let messages = sender.sent();
        let token = messages
            .last()
            .unwrap()
            .email
            .text_body()
            .split_once("#token=")
            .unwrap()
            .1
            .split_whitespace()
            .next()
            .unwrap();
        let current = runner(&app.router, "GET", "", token, None).await;
        assert_eq!(current.status, 200);
        let notice = current.json()["notice"].clone();
        let started = runner(
            &app.router,
            "POST",
            "/start",
            token,
            Some(&json!({
                "notice_version":notice["version"],"notice_sha256":notice["sha256"]
            })),
        )
        .await;
        assert_eq!(started.status, 200);
        let mut answers = serde_json::Map::new();
        for (i, item) in started.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
        {
            answers.insert(
                item["id"].as_str().unwrap().to_owned(),
                json!({
                    "revision":1,"option_id":item["options"][usize::from(i >= correct)]["id"]
                }),
            );
        }
        let submitted = runner(
            &app.router,
            "POST",
            "/submit",
            token,
            Some(&json!({"answers":answers})),
        )
        .await;
        assert_eq!(submitted.status, 200, "{}", submitted.text);
        let detail = staff("GET", format!("/assessment-submissions/{id}"), None)
            .await
            .json();
        assert_eq!(detail["score"]["percent_hundredths"], correct * 2000);
        assert_eq!(detail["progression"]["outcome"], expected);
        let list = staff("GET", format!("{path}/assessments"), None)
            .await
            .json();
        assert_eq!(list["items"][0]["progression"], detail["progression"]);
        let response = staff("GET", path.clone(), None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        let view = response.json();
        assert_eq!(view["stage_id"], stage);
        assert_eq!(
            view["automation_runs"].as_array().unwrap().len(),
            if expected == "advanced" { 2 } else { 1 }
        );
        assert_eq!(view["automation_runs"][0]["status"], "sent");
        if expected == "not_passed" {
            assert_eq!(view["history"][0]["id"], transition);
            assert!(detail["progression"]["transition_id"].is_null());
            continue;
        }
        let advanced = &view["history"][0];
        assert_eq!(
            advanced["id"], detail["progression"]["transition_id"],
            "{view}"
        );
        assert_eq!(advanced["moved_by"], json!({"kind":"assessment","id":id}));
        let queued = testing::pipeline::queued_stage_entry_jobs(&app.pool).await;
        let advanced_id: Uuid = serde_json::from_value(advanced["id"].clone()).unwrap();
        assert_eq!(queued.iter().filter(|&&id| id == advanced_id).count(), 1);
        let entry = json!({"organization_id":org,"transition_id":advanced["id"]});
        assert!(worker.handle(&entry).await.unwrap());
        assert!(worker.handle(&entry).await.unwrap());

        let api_key = common::call(
            &app.router,
            "POST",
            "/v1/api-keys",
            &session,
            Some(json!({"name":"Integration","grant":{"role":"admin"}})),
        )
        .await;
        assert_eq!(api_key.status, 201, "{}", api_key.text);
        let credentials = api_key.json();
        let mut request = common::session_request(
            "POST",
            &format!("{prefix}{path}/move-stage"),
            None,
            Some(&json!({
                "from_stage_id":interview,"to_stage_id":first.applied_stage_id,"expected_revision":view["revision"]
            })),
        );
        request.headers_mut().insert(
            header::AUTHORIZATION,
            format!("Bearer {}", credentials["key"].as_str().unwrap())
                .parse()
                .unwrap(),
        );
        let moved = send(&app.router, request).await;
        assert_eq!(moved.status, 200, "{}", moved.text);
        for role in [BusinessUnitRole::Recruiter, BusinessUnitRole::Interviewer] {
            let user = testing::insert_user(
                &app.pool,
                org,
                &format!("{}@example.test", role.as_str()),
                OrgRole::Member,
                None,
            )
            .await;
            testing::insert_membership(&app.pool, org, user, unit, role).await;
            let reader = common::session_for(&app.pool, org, user).await;
            let response = common::call(
                &app.router,
                "GET",
                &format!("{prefix}{path}"),
                &reader,
                None,
            )
            .await;
            if role == BusinessUnitRole::Recruiter {
                assert_eq!(response.status, 200, "{}", response.text);
                let history = response.json()["history"].clone();
                assert_eq!(
                    history[0]["moved_by"],
                    json!({"kind":"api_key","id":credentials["api_key"]["id"]})
                );
                assert_eq!(history[1]["moved_by"], json!({"kind":"assessment","id":id}));
            } else {
                // The pipeline matrix denies an interviewer the application itself.
                // Exercise the reader projection on the actual pair returned by the move.
                assert_eq!(response.status, 403);
                assert!(!response.text.contains(id));
                let permissions = ats_core::auth::permissions::Permissions::for_user(
                    OrgRole::Member,
                    &[(unit, role)].into(),
                );
                let history = moved.json()["history"].clone();
                let project = |index: usize| {
                    let principal: ats_api::pipeline_contract::PipelinePrincipal =
                        serde_json::from_value(history[index]["moved_by"].clone()).unwrap();
                    serde_json::to_vec(&principal.for_reader(&permissions, unit)).unwrap()
                };
                assert_eq!(project(0), project(1));
                assert_eq!(project(0), br#"{"kind":"automated","id":null}"#);
            }
        }
    }
    assert_eq!(sender.sent().len(), 3);
    assert_eq!(sender.sent()[1].email.subject(), "Interview");
}

#[tokio::test]
async fn sharing_without_the_public_origin_is_refused_and_keeps_the_link() {
    use ats_core::auth::{OrgRole, api_keys::ApiKeyToken, permissions::ApiKeyGrant};
    use ats_core::ids::ApiKeyId;
    use ats_core::repo::api_keys::{self, NewApiKey};
    use serde_json::json;

    let (mut app, org, unit, session, application) = fixture().await;
    enable_links(&mut app);
    let prefix = format!("/v1/business-units/{unit}");
    let staff = |router: &axum::Router, method: &str, path: String, body| {
        let request =
            common::session_request(method, &format!("{prefix}{path}"), Some(&session), body);
        let router = router.clone();
        async move { send(&router, request).await }
    };
    let template = json!({"kind": "disc", "title": "DISC", "time_limit_minutes": 20});
    let template = staff(
        &app.router,
        "POST",
        "/assessment-templates".into(),
        Some(&template),
    )
    .await;
    let body = json!({"template_id": template.json()["id"]});
    let path = format!("/applications/{}/assessments", application.application_id);
    let sent = staff(&app.router, "POST", path, Some(&body)).await;
    assert_eq!(sent.status, 201);
    let id = sent.json()["id"].as_str().unwrap().to_owned();

    let actor =
        testing::insert_user(&app.pool, org, "key@example.test", OrgRole::Owner, None).await;
    let token = ApiKeyToken::generate();
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    api_keys::create(
        &mut tx,
        &NewApiKey {
            id: ApiKeyId::new(),
            token: &token,
            name: "sharing",
            grant: ApiKeyGrant::OrganizationAdmin,
            created_by: actor,
            now: common::start_time(),
            expires_at: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    app.configure_scheduling(|mut state| {
        state.assessment_link_key =
            Some(AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap());
        state.auth.public_origin = None;
        state
    });
    let detail = format!("/assessment-submissions/{id}");
    let before = staff(&app.router, "GET", detail.clone(), None).await.json();
    let mut request =
        common::session_request("POST", &format!("{prefix}{detail}/share"), None, None);
    request.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {}", token.expose()).parse().unwrap(),
    );
    let refused = send(&app.router, request).await;
    assert_eq!(refused.status, 500, "{}", refused.text);
    let after = staff(&app.router, "GET", detail, None).await.json();
    assert_eq!(after["link_version"], before["link_version"]);
}
