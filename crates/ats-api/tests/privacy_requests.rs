//! Candidate review requests (consent and privacy spec §7.5).

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{Clock, FakeProvider};
use ats_core::country_packs::Purpose;
use ats_core::ids::{AiAuditEntryId, CandidateId};
use ats_core::privacy::audit::Actor;
use ats_core::privacy::consents::ConsentAction;
use ats_core::testing;
use ats_core::testing::ai_feature::{self, ScoreOutcome, ScoringFeature, append_consent};
use common::portal::{PORTAL_COOKIE, correct_email_during, create_candidate, portal_call};
use common::team::{MailpitSender, Org, assert_problem, org};
use common::{AuthApp, ORIGIN, PEER, call, from_peer, send, start_time};
use proptest::prelude::*;
use serde_json::{Value, json};

async fn candidate(app: &AuthApp, org: &Org, country: &str, email: &str) -> CandidateId {
    let created = create_candidate(
        app,
        &org.owner_token,
        org.unit,
        json!({ "full_name": "Ana Example", "email": email, "country_code": country }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    CandidateId::from_uuid(serde_json::from_value(created.json()["id"].clone()).unwrap())
}

async fn portal_session(app: &AuthApp, org: &Org, id: CandidateId) -> String {
    let (_, token) = common::portal::insert_portal_session(
        &app.pool,
        org.id,
        org.unit,
        id,
        "review-session@ats.veytor.test",
        app.clock.now(),
    )
    .await;
    token.cookie_value().to_owned()
}

async fn create_request(app: &AuthApp, token: &str, kind: &str) -> Value {
    let created = portal_call(
        &app.router,
        "POST",
        "/v1/portal/requests",
        token,
        Some(json!({ "kind": kind, "message": "Please check my application." })),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    created.json()
}

#[tokio::test]
async fn review_deadlines_follow_the_effective_profile_and_both_lists_show_overdue_first() {
    let app = AuthApp::new().await;
    let org = org(&app, "deadlines").await;
    let changed = call(
        &app.router,
        "PATCH",
        &format!("/v1/business-units/{}", org.unit),
        &org.owner_token,
        Some(json!({ "country_code": "US" })),
    )
    .await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    let br = candidate(&app, &org, "BR", "br@example.com").await;
    let us = candidate(&app, &org, "US", "us@example.com").await;
    let us_request = create_request(&app, &portal_session(&app, &org, us).await, "dispute").await;
    let br_request =
        create_request(&app, &portal_session(&app, &org, br).await, "human_review").await;
    assert_eq!(br_request["due_at"], "2026-12-15T10:00:00Z");
    assert_eq!(us_request["due_at"], "2027-01-14T10:00:00Z");

    let unit = format!(
        "/v1/business-units/{}/privacy-requests?status=open",
        org.unit
    );
    let register = format!(
        "/v1/privacy-requests?status=open&kind=human_review&business_unit_id={}&overdue=true",
        org.unit
    );
    app.clock.advance(Duration::from_secs(15 * 86_400));
    let at_deadline = testing::insert_session(&app.pool, org.id, org.owner, app.clock.now()).await;
    let exactly_due = call(
        &app.router,
        "GET",
        &register,
        at_deadline.cookie_value(),
        None,
    )
    .await;
    assert_eq!(exactly_due.status, 200, "{}", exactly_due.text);
    assert_eq!(exactly_due.json()["items"], json!([]));

    app.clock.advance(Duration::from_secs(1));
    let unit_list = call(&app.router, "GET", &unit, at_deadline.cookie_value(), None).await;
    assert_eq!(unit_list.status, 200, "{}", unit_list.text);
    assert_eq!(unit_list.json()["items"][0]["id"], br_request["id"]);
    assert_eq!(unit_list.json()["items"][0]["overdue"], true);
    assert_eq!(unit_list.json()["items"][1]["id"], us_request["id"]);
    assert_eq!(unit_list.json()["items"][1]["overdue"], false);
    let only_overdue = call(
        &app.router,
        "GET",
        &register,
        at_deadline.cookie_value(),
        None,
    )
    .await;
    assert_eq!(only_overdue.status, 200, "{}", only_overdue.text);
    let rows = only_overdue.json();
    assert_eq!(rows["items"].as_array().unwrap().len(), 1);
    assert_eq!(rows["items"][0]["id"], br_request["id"]);
}

#[tokio::test]
async fn every_resolution_sends_one_email_and_keeps_the_answer_in_the_portal() {
    let sender = MailpitSender::new();
    let app = AuthApp::with_email(sender.clone()).await;
    let org = org(&app, "reviews").await;
    let email = "reviews@example.com";
    let id = candidate(&app, &org, "BR", email).await;
    let cookie = portal_session(&app, &org, id).await;
    let answer = "We checked the record. This answer is private.";
    let link = format!("{ORIGIN}/privacy/{}", org.slug);
    let initial_count = sender.sent().len();

    for (index, resolution) in ["confirmed", "changed", "not_applicable"]
        .into_iter()
        .enumerate()
    {
        let created = create_request(&app, &cookie, "dispute").await;
        app.background.idle().await;
        assert_eq!(sender.sent().len(), initial_count + index * 2 + 1);
        let confirmation = sender.last().await;
        assert_eq!(
            confirmation.to[0],
            testing::mailpit::MailpitAddress::new("", email)
        );
        assert!(confirmation.text.contains(&link));
        let request_id = created["id"].as_str().unwrap();
        let resolve = format!(
            "/v1/business-units/{}/privacy-requests/{request_id}/resolve",
            org.unit
        );
        let body = json!({ "resolution": resolution, "response": answer });
        let resolved = call(
            &app.router,
            "POST",
            &resolve,
            &org.owner_token,
            Some(body.clone()),
        )
        .await;
        assert_eq!(resolved.status, 200, "{}", resolved.text);
        assert_eq!(resolved.json()["status"], "completed");
        assert_eq!(resolved.json()["resolution"], resolution);
        assert_eq!(resolved.json()["completed_at"], start_time().to_string());
        assert!(resolved.json().get("response").is_none());
        app.background.idle().await;
        let notification = sender.last().await;
        assert_eq!(notification.to[0], confirmation.to[0]);
        assert_ne!(notification.subject, confirmation.subject);
        assert!(notification.text.contains(&link));
        assert!(!notification.text.contains(answer));

        let detail = portal_call(
            &app.router,
            "GET",
            &format!("/v1/portal/requests/{request_id}"),
            &cookie,
            None,
        )
        .await;
        assert_eq!(detail.status, 200, "{}", detail.text);
        assert_eq!(detail.json()["response"], answer);
        let retry = call(&app.router, "POST", &resolve, &org.owner_token, Some(body)).await;
        assert_problem(&retry, 409, "conflict");
        app.background.idle().await;
        assert_eq!(sender.sent().len(), initial_count + index * 2 + 2);
    }

    let register = call(
        &app.router,
        "GET",
        "/v1/privacy-requests",
        &org.owner_token,
        None,
    )
    .await;
    assert_eq!(register.status, 200, "{}", register.text);
    assert!(!register.text.contains(answer));
    let overview = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None).await;
    for request in overview.json()["requests"].as_array().unwrap() {
        assert_eq!(request["has_response"], true);
        assert!(request.get("response").is_none());
    }
    assert_eq!(overview.json()["requests"].as_array().unwrap().len(), 3);
    let trail = testing::snapshot(&app.pool, "audit_logs").await;
    assert_eq!(
        trail
            .iter()
            .filter(|row| row.contains("privacy_request.created"))
            .count(),
        3
    );
    assert_eq!(
        trail
            .iter()
            .filter(|row| row.contains("privacy_request.resolved"))
            .count(),
        3
    );
    assert!(
        trail
            .iter()
            .all(|row| !row.contains(answer) && !row.contains(email))
    );
}

async fn score(app: &AuthApp, org: &Org, id: CandidateId) -> AiAuditEntryId {
    append_consent(
        &app.pool,
        org.id,
        org.unit,
        id,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        app.clock.now(),
    )
    .await;
    let fake = Arc::new(FakeProvider::new());
    fake.respond_for(
        ai_feature::LLM_PURPOSE,
        json!({ "score": 75, "citations": ["Name: Ana Example"] }),
    );
    let feature = ScoringFeature::new(
        app.pool.clone(),
        ai_feature::fake_gateway(fake, app.clock.clone()),
        app.clock.clone(),
    );
    let ScoreOutcome::Stored(entry) = feature
        .score(org.id, org.unit, id, Actor::System)
        .await
        .unwrap()
    else {
        panic!("the evaluation was not stored");
    };
    entry
}

#[tokio::test]
async fn both_exports_include_every_section_and_record_a_completed_request() {
    let app = AuthApp::new().await;
    let org = org(&app, "exports").await;
    let id = candidate(&app, &org, "BR", "exports@example.com").await;
    let another = candidate(&app, &org, "US", "other-candidate@example.com").await;
    let applied_at = app.clock.now();
    testing::pipeline::insert_application(&app.pool, org.id, org.unit, id, org.owner, applied_at)
        .await;
    let cookie = portal_session(&app, &org, id).await;
    let entry = score(&app, &org, id).await;
    app.clock.advance(Duration::from_secs(1));
    append_consent(
        &app.pool,
        org.id,
        org.unit,
        id,
        Purpose::AiScoring,
        ConsentAction::Withdrawn,
        1,
        None,
        app.clock.now(),
    )
    .await;

    let review = portal_call(
        &app.router,
        "POST",
        "/v1/portal/requests",
        &cookie,
        Some(json!({
            "kind": "human_review",
            "ai_audit_entry_id": entry,
            "message": "Please review this evaluation.",
        })),
    )
    .await;
    assert_eq!(review.status, 201, "{}", review.text);
    let other_cookie = portal_session(&app, &org, another).await;
    let wrong_candidate = portal_call(
        &app.router,
        "POST",
        "/v1/portal/requests",
        &other_cookie,
        Some(json!({
            "kind": "human_review",
            "ai_audit_entry_id": entry,
            "message": "Please review this evaluation.",
        })),
    )
    .await;
    assert_problem(&wrong_candidate, 404, "not-found");

    let portal = portal_call(&app.router, "GET", "/v1/portal/export", &cookie, None).await;
    assert_eq!(portal.status, 200, "{}", portal.text);
    assert_eq!(portal.content_type(), "application/json");
    assert!(
        portal.headers["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );
    assert_eq!(portal.headers["cache-control"], "private, no-store");

    let path = format!("/v1/business-units/{}/candidates/{id}/export", org.unit);
    let staff = call(&app.router, "POST", &path, &org.owner_token, None).await;
    assert_eq!(staff.status, 200, "{}", staff.text);
    for (response, lists_itself) in [(portal, false), (staff, true)] {
        let exported = response.json();
        assert_eq!(exported["format"], "talvoro.candidate-export");
        assert_eq!(exported["version"], 1);
        assert_eq!(exported["generated_at"], app.clock.now().to_string());
        assert_eq!(exported["controller"]["organization_name"], "exports Inc.");
        assert_eq!(exported["candidate"]["id"], id.to_string());
        assert_eq!(exported["candidate"]["email"], "exports@example.com");
        assert_eq!(
            exported["applications"],
            json!([{
                "job_title": "Example job",
                "stage_history": [
                    { "from_stage": null, "to_stage": "Applied", "moved_at": applied_at.to_string() }
                ]
            }])
        );
        assert_eq!(exported["consents"].as_array().unwrap().len(), 2);
        assert_eq!(exported["consents"][0]["action"], "granted");
        assert_eq!(exported["consents"][1]["action"], "withdrawn");
        let evaluation = &exported["ai_evaluations"][0];
        assert_eq!(evaluation["id"], entry.to_string());
        assert_eq!(evaluation["outcome"]["score"], 75);
        assert!(evaluation["weights"]["criteria"].is_array());
        let requests = exported["requests"].as_array().unwrap();
        assert!(
            requests
                .iter()
                .any(|request| request["id"] == review.json()["id"])
        );
        // The document is sent before its own request completes. A staff export lists it as
        // open; the candidate's own unfinished download is not listed.
        assert_eq!(
            requests
                .iter()
                .any(|request| request["kind"] == "export" && request["status"] == "open"),
            lists_itself
        );
        assert_eq!(exported["files"], json!([]));
        assert!(!response.text.contains("other-candidate@example.com"));
        assert!(!response.text.contains(&cookie));
    }
    let register = call(
        &app.router,
        "GET",
        "/v1/privacy-requests?kind=export&status=completed",
        &org.owner_token,
        None,
    )
    .await;
    let register = register.json();
    let entries = register["items"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    for source in ["candidate", "staff"] {
        assert!(
            entries
                .iter()
                .any(|request| request["requested_by"] == source)
        );
    }

    testing::anonymize_candidate(&app.pool, id, app.clock.now()).await;
    let erased = call(&app.router, "POST", &path, &org.owner_token, None).await;
    assert_problem(&erased, 410, "candidate-anonymized");
    let trail = testing::snapshot(&app.pool, "audit_logs").await;
    assert_eq!(
        trail
            .iter()
            .filter(|row| row.contains("export.generated"))
            .count(),
        2
    );
}

#[tokio::test]
async fn an_export_waiting_on_a_candidate_cannot_outlast_an_email_correction() {
    let app = AuthApp::new().await;
    let org = org(&app, "export-corrected").await;
    let id = candidate(&app, &org, "BR", "previous@example.com").await;
    let cookie = portal_session(&app, &org, id).await;
    let rejected = correct_email_during(
        &app,
        &org,
        id,
        "corrected@example.com",
        portal_call(&app.router, "GET", "/v1/portal/export", &cookie, None),
    )
    .await;
    assert_problem(&rejected, 401, "unauthenticated");

    let register = call(
        &app.router,
        "GET",
        "/v1/privacy-requests?kind=export",
        &org.owner_token,
        None,
    )
    .await;
    assert_eq!(register.status, 200, "{}", register.text);
    assert_eq!(register.json()["items"], json!([]));
}

#[tokio::test]
async fn a_request_waiting_to_be_created_cannot_use_a_revoked_session() {
    let app = AuthApp::new().await;
    let org = org(&app, "request-create-corrected").await;
    let id = candidate(&app, &org, "BR", "previous@example.com").await;
    let cookie = portal_session(&app, &org, id).await;
    let rejected = correct_email_during(
        &app,
        &org,
        id,
        "corrected@example.com",
        portal_call(
            &app.router,
            "POST",
            "/v1/portal/requests",
            &cookie,
            Some(json!({ "kind": "dispute", "message": "Please check my application." })),
        ),
    )
    .await;
    assert_problem(&rejected, 401, "unauthenticated");

    let register = call(
        &app.router,
        "GET",
        "/v1/privacy-requests",
        &org.owner_token,
        None,
    )
    .await;
    assert_eq!(register.status, 200, "{}", register.text);
    assert_eq!(register.json()["items"], json!([]));
}

#[tokio::test]
async fn a_request_read_rechecks_the_session_after_authentication() {
    use ats_api::auth::portal::PortalSession;
    use ats_api::error::ApiError;
    use ats_api::routes::privacy_requests::get_portal_request;
    use axum::extract::{FromRequestParts, Path, State};
    use common::portal::portal_request;

    let app = AuthApp::new().await;
    let org = org(&app, "request-read-corrected").await;
    let id = candidate(&app, &org, "BR", "previous@example.com").await;
    let cookie = portal_session(&app, &org, id).await;
    let created = create_request(&app, &cookie, "dispute").await;
    let request_id = created["id"].as_str().unwrap();
    let path = format!("/v1/portal/requests/{request_id}");
    let request = portal_request("GET", &path, Some(&cookie), None, PEER);
    let state = common::state(app.pool.clone()).with_clock(app.clock.clone());
    let (mut parts, _) = request.into_parts();
    let ctx = PortalSession::from_request_parts(&mut parts, &state)
        .await
        .expect("the request carries a portal cookie");

    // Complete the correction between the extractor and the read handler.
    let correction = call(
        &app.router,
        "PATCH",
        &format!("/v1/business-units/{}/candidates/{id}", org.unit),
        &org.owner_token,
        Some(json!({ "email": "corrected@example.com" })),
    )
    .await;
    assert_eq!(correction.status, 200, "{}", correction.text);
    assert!(matches!(
        get_portal_request(State(state), ctx, Path(request_id.to_owned())).await,
        Err(ApiError::Unauthenticated)
    ));

    // The request was filed under the previous address, so the new one does not read it.
    let fresh_cookie = portal_session(&app, &org, id).await;
    let withheld = portal_call(&app.router, "GET", &path, &fresh_cookie, None).await;
    assert_problem(&withheld, 404, "not-found");

    let restored = call(
        &app.router,
        "PATCH",
        &format!("/v1/business-units/{}/candidates/{id}", org.unit),
        &org.owner_token,
        Some(json!({ "email": "previous@example.com" })),
    )
    .await;
    assert_eq!(restored.status, 200, "{}", restored.text);
    let cookie = portal_session(&app, &org, id).await;
    let visible = portal_call(&app.router, "GET", &path, &cookie, None).await;
    assert_eq!(visible.status, 200, "{}", visible.text);
}

/// `GET /v1/portal/export` writes a register row and an audit row, so a browser request from
/// another site is refused before anything is written; a same-origin request, or one from a client
/// that sends no fetch metadata, still downloads the export.
#[tokio::test]
async fn the_portal_export_refuses_cross_site_requests_and_writes_nothing() {
    let app = AuthApp::new().await;
    let org = org(&app, "export-csrf").await;
    let id = candidate(&app, &org, "BR", "export-csrf@example.com").await;
    let cookie = portal_session(&app, &org, id).await;
    let export = |headers: &[(&str, &str)]| {
        let mut builder = axum::http::Request::builder()
            .method("GET")
            .uri("/v1/portal/export")
            .header("cookie", format!("{PORTAL_COOKIE}={cookie}"))
            .header(
                "talvoro-portal-session-reference",
                common::portal::fixture_reference(&cookie).unwrap(),
            );
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        from_peer(builder.body(axum::body::Body::empty()).unwrap(), PEER)
    };
    let requests = testing::snapshot(&app.pool, "privacy_requests").await;
    let audit = testing::snapshot(&app.pool, "audit_logs").await;

    for headers in [
        vec![("sec-fetch-site", "cross-site")],
        vec![("sec-fetch-site", "same-site")],
        vec![("sec-fetch-site", "cross-site"), ("origin", ORIGIN)],
        vec![("origin", "https://evil.example.com")],
        vec![
            ("sec-fetch-site", "same-origin"),
            ("origin", "https://evil.example.com"),
        ],
        vec![("origin", ORIGIN), ("origin", ORIGIN)],
    ] {
        let response = send(&app.router, export(&headers)).await;
        assert_problem(&response, 403, "csrf-rejected");
    }
    assert_eq!(
        testing::snapshot(&app.pool, "privacy_requests").await,
        requests
    );
    assert_eq!(testing::snapshot(&app.pool, "audit_logs").await, audit);

    for headers in [
        vec![("sec-fetch-site", "same-origin"), ("origin", ORIGIN)],
        vec![("sec-fetch-site", "same-origin")],
        vec![("sec-fetch-site", "none")],
        vec![("origin", ORIGIN)],
        vec![],
    ] {
        let response = send(&app.router, export(&headers)).await;
        assert_eq!(response.status, 200, "{headers:?}: {}", response.text);
    }
    let exports = testing::snapshot(&app.pool, "privacy_requests").await;
    // One session, one request: the later downloads deliver it again.
    assert_eq!(exports.len(), requests.len() + 1);
    let trail = testing::snapshot(&app.pool, "audit_logs").await;
    let written = |action| trail.iter().filter(|row| row.contains(action)).count();
    assert_eq!(written("export.generated"), 1);
    assert_eq!(written("export.redelivered"), 4);
}

/// These cases use real foreign request and evaluation IDs, including when the caller substitutes
/// their own unit in the path. The existing all-operation property also runs against RLS alone.
async fn foreign_privacy_case(
    app: &AuthApp,
    caller: &Org,
    foreign: &Org,
    kind: &str,
    message: &str,
    resolution: &str,
) {
    let own_email = format!("own-{}@example.com", uuid::Uuid::new_v4().simple());
    let foreign_email = format!("foreign-{}@example.com", uuid::Uuid::new_v4().simple());
    let own_id = candidate(app, caller, "BR", &own_email).await;
    let foreign_id = candidate(app, foreign, "US", &foreign_email).await;
    let own_portal = portal_session(app, caller, own_id).await;
    let foreign_portal = portal_session(app, foreign, foreign_id).await;
    let evaluation = score(app, foreign, foreign_id).await;
    let stored = portal_call(
        &app.router,
        "POST",
        "/v1/portal/requests",
        &foreign_portal,
        Some(json!({ "kind": kind, "message": message })),
    )
    .await;
    assert_eq!(stored.status, 201, "{}", stored.text);
    let request_id = stored.json()["id"].as_str().unwrap().to_owned();
    let before = testing::snapshot(&app.pool, "privacy_requests").await;
    let detail = format!("/v1/portal/requests/{request_id}");
    let response = portal_call(&app.router, "GET", &detail, &own_portal, None).await;
    assert_problem(&response, 404, "not-found");
    let response = portal_call(
        &app.router,
        "POST",
        "/v1/portal/requests",
        &own_portal,
        Some(
            json!({ "kind": "human_review", "message": message, "ai_audit_entry_id": evaluation }),
        ),
    )
    .await;
    assert_problem(&response, 404, "not-found");

    for unit in [caller.unit, foreign.unit] {
        let resolve = format!("/v1/business-units/{unit}/privacy-requests/{request_id}/resolve");
        let response = call(
            &app.router,
            "POST",
            &resolve,
            &caller.owner_token,
            Some(json!({ "resolution": resolution, "response": message })),
        )
        .await;
        assert_problem(&response, 404, "not-found");
        let export = format!("/v1/business-units/{unit}/candidates/{foreign_id}/export");
        let response = call(&app.router, "POST", &export, &caller.owner_token, None).await;
        assert_problem(&response, 404, "not-found");
    }

    let unit_list = format!("/v1/business-units/{}/privacy-requests", foreign.unit);
    let response = call(&app.router, "GET", &unit_list, &caller.owner_token, None).await;
    assert_problem(&response, 404, "not-found");
    let register = format!("/v1/privacy-requests?business_unit_id={}", foreign.unit);
    let response = call(&app.router, "GET", &register, &caller.owner_token, None).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json()["items"], json!([]));
    assert_eq!(
        testing::snapshot(&app.pool, "privacy_requests").await,
        before
    );

    let response = portal_call(&app.router, "GET", "/v1/portal/export", &own_portal, None).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let document = response.json();
    assert_eq!(document["candidate"]["email"], own_email);
    assert_eq!(document["ai_evaluations"], json!([]));
    assert!(!response.text.contains(&foreign_email));
    assert!(!response.text.contains(&request_id));
    let after = testing::snapshot(&app.pool, "privacy_requests").await;
    let foreign_org = foreign.id.to_string();
    let before_foreign: Vec<_> = before
        .iter()
        .filter(|row| row.contains(&foreign_org))
        .collect();
    let after_foreign: Vec<_> = after
        .iter()
        .filter(|row| row.contains(&foreign_org))
        .collect();
    assert!(!before_foreign.is_empty());
    assert_eq!(before_foreign, after_foreign);
}

#[test]
fn privacy_requests_and_exports_never_cross_tenants() {
    use proptest::test_runner::{Config, TestRunner};

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (app, first, second) = runtime.block_on(async {
        let app = AuthApp::new().await;
        common::assert_rls_applies(&app.pool).await;
        let first = org(&app, "first").await;
        let second = org(&app, "second").await;
        (app, first, second)
    });
    let inputs = (
        any::<bool>(),
        prop::sample::select(vec!["dispute", "human_review"]),
        "[A-Za-z0-9]{1,24}",
        prop::sample::select(vec!["confirmed", "changed", "not_applicable"]),
    );
    let mut runner = TestRunner::new(Config {
        cases: 16,
        failure_persistence: None,
        ..Default::default()
    });
    runner
        .run(&inputs, |(forward, kind, message, resolution)| {
            let (caller, foreign) = if forward {
                (&first, &second)
            } else {
                (&second, &first)
            };
            runtime.block_on(foreign_privacy_case(
                &app, caller, foreign, kind, &message, resolution,
            ));
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn the_audit_rows_of_a_recorded_request_keep_the_date_entered() {
    let app = AuthApp::new().await;
    let org = org(&app, "recorded-date").await;
    let mut ids = Vec::new();
    for (email, phone) in [
        ("plain@example.com", "+14155550100"),
        ("checked@example.com", "+14155550101"),
    ] {
        let created = create_candidate(
            &app,
            &org.owner_token,
            org.unit,
            json!({ "full_name": "Ana Example", "email": email, "phone": phone, "country_code": "BR" }),
        )
        .await;
        assert_eq!(created.status, 201, "{}", created.text);
        ids.push(created.json());
    }
    // A day earlier, so the date entered differs from the day the row is written.
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE candidates SET created_at = created_at - interval '1 day'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let entered =
        (app.clock.now() - jiff::SignedDuration::from_hours(24)).to_string()[..10].to_owned();

    for (candidate, phone_checked) in ids.iter().zip([false, true]) {
        let id = candidate["id"].as_str().unwrap();
        let mut body = json!({ "kind": "export", "received_via": "letter",
            "received_on": entered, "identity_checked": true, "phone_checked": phone_checked });
        if phone_checked {
            body["phone_revision"] = candidate["phone_revision"].clone();
        }
        let recorded = call(
            &app.router,
            "POST",
            &format!(
                "/v1/business-units/{}/candidates/{id}/privacy-requests",
                org.unit
            ),
            &org.owner_token,
            Some(body),
        )
        .await;
        assert_eq!(recorded.status, 201, "{}", recorded.text);
    }

    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    for (action, rows) in [
        ("privacy_request.created", 2),
        ("candidate.phone_enrolled", 1),
    ] {
        let dates: Vec<String> = sqlx::query_scalar(
            "SELECT COALESCE(details->>'received_on', '') FROM audit_logs WHERE action = $1",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        assert_eq!(dates, vec![entered.clone(); rows], "{action}");
    }
}
