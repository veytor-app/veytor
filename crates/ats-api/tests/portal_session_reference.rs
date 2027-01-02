//! ATS-002 S8a: a protected action is bound to the session of its displayed overview.
mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::Clock;
use ats_core::email::RecordingEmailSender;
use ats_core::ids::CandidateId;
use ats_core::testing;
use common::portal::{create_candidate, portal_call, unbound_portal_request};
use common::team::{Org, assert_problem, org};
use common::{AuthApp, TestResponse};
use serde_json::{Value, json};

async fn candidate(app: &AuthApp, org: &Org, email: &str) -> CandidateId {
    let created = create_candidate(
        app,
        &org.owner_token,
        org.unit,
        json!({
            "full_name": "Privacy Candidate", "email": email, "country_code": "BR"
        }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    CandidateId::from_uuid(serde_json::from_value(created.json()["id"].clone()).unwrap())
}

async fn sign_in(app: &AuthApp, org: &Org, candidate: CandidateId) -> (String, Value) {
    let (_, token) = testing::insert_portal_session(
        &app.pool,
        org.id,
        org.unit,
        candidate,
        "reference@ats.veytor.test",
        app.clock.now(),
    )
    .await;
    let cookie = token.cookie_value().to_owned();
    let overview = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None).await;
    assert_eq!(overview.status, 200, "{}", overview.text);
    (cookie, overview.json())
}

async fn action(
    app: &AuthApp,
    method: &str,
    path: &str,
    cookie: &str,
    body: Option<Value>,
    reference: Option<&str>,
    key: Option<&str>,
) -> TestResponse {
    let mut body = body;
    if let (Some(body), Some(reference)) = (&mut body, reference) {
        body["session_reference"] = json!(reference);
    }
    let mut request =
        unbound_portal_request(method, path, Some(cookie), body.as_ref(), common::PEER);
    if let (true, Some(reference)) = (path == "/v1/portal/export", reference) {
        request.headers_mut().insert(
            "veytor-portal-session-reference",
            reference.parse().unwrap(),
        );
    }
    if let Some(key) = key {
        request
            .headers_mut()
            .insert("idempotency-key", key.parse().unwrap());
    }
    common::send(&app.router, request).await
}

#[derive(Debug, PartialEq, Eq)]
struct Effects {
    rows: Vec<Vec<String>>,
    tasks: Vec<String>,
    emails: usize,
}

async fn effects(app: &AuthApp, sender: &RecordingEmailSender) -> Effects {
    app.background.idle().await;
    let mut snapshots = Vec::new();
    for table in [
        "candidates",
        "privacy_consents",
        "privacy_requests",
        "audit_logs",
        "object_deletions",
        "key_notice_outcomes",
    ] {
        snapshots.push(testing::snapshot(&app.pool, table).await);
    }
    let tasks = sqlx::query_scalar("SELECT row_to_json(t)::text FROM underway.task t ORDER BY 1")
        .fetch_all(&app.pool)
        .await
        .unwrap();
    Effects {
        rows: snapshots,
        tasks,
        emails: sender.sent().len(),
    }
}

fn reference(me: &Value) -> &str {
    me["session_reference"].as_str().unwrap()
}

/// A request waiting for an identity check, as a phone session files an export or an erasure.
async fn waiting_request(app: &AuthApp, org: &Org, candidate: CandidateId) -> String {
    let id = uuid::Uuid::new_v4();
    let now = app.clock.now();
    let mut tx = testing::tenant_tx(&app.pool, org.id).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO privacy_requests
                 (id, organization_id, business_unit_id, candidate_id, kind, status,
                  requested_by, created_at, due_at)
             VALUES ('{id}', '{}', '{}', '{candidate}', 'export', 'awaiting_identity_check',
                     'candidate', '{now}', '{now}')",
            org.id, org.unit
        ),
    )
    .await;
    tx.commit().await.unwrap();
    id.to_string()
}

fn assert_conflict(response: &TestResponse, references: &[&str]) {
    assert_problem(response, 409, "portal-session-changed");
    for reference in references {
        assert!(!response.text.contains(reference));
    }
    assert!(!response.text.contains("Privacy Candidate"));
    assert!(!response.text.contains("@example.com"));
    for field in [
        "candidate",
        "session_reference",
        "receipt",
        "id",
        "download_url",
    ] {
        assert!(response.json().get(field).is_none(), "{field}");
    }
    assert!(!response.headers.contains_key("content-disposition"));
}

#[tokio::test]
async fn the_export_accepts_the_old_reference_header_and_refuses_two_different_ones() {
    const NEW: &str = "veytor-portal-session-reference";
    const OLD: &str = "talvoro-portal-session-reference";
    let app = AuthApp::with_email(Arc::new(RecordingEmailSender::new())).await;
    let acme = org(&app, "acme").await;
    let target = candidate(&app, &acme, "target@example.com").await;
    let (cookie, me) = sign_in(&app, &acme, target).await;
    let current = reference(&me);
    let export = |cookie: Option<&str>, headers: &[(&'static str, &str)]| {
        let mut request =
            unbound_portal_request("GET", "/v1/portal/export", cookie, None, common::PEER);
        for (name, value) in headers {
            request.headers_mut().insert(*name, value.parse().unwrap());
        }
        common::send(&app.router, request)
    };

    for headers in [vec![(OLD, current)], vec![(NEW, current), (OLD, current)]] {
        let response = export(Some(&cookie), &headers).await;
        assert_eq!(response.status, 200, "{}", response.text);
        let document = response.json();
        assert_eq!(document["spam_clusters"], json!([]));
        assert_eq!(document["outreach"]["sourcing_profile"], Value::Null);
        assert_eq!(document["outreach"]["prospects"], json!([]));
    }
    for session in [Some(cookie.as_str()), None] {
        let response = export(session, &[(NEW, current), (OLD, "other")]).await;
        assert_problem(&response, 400, "malformed-request");
    }
}

#[tokio::test]
async fn every_protected_action_rejects_all_three_genuine_foreign_references_without_effects() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let globex = org(&app, "globex").await;
    let target = candidate(&app, &acme, "target@example.com").await;
    let neighbor = candidate(&app, &acme, "neighbor@example.com").await;
    let foreign = candidate(&app, &globex, "foreign@example.com").await;
    let (_, previous) = sign_in(&app, &acme, target).await;
    let (_, same_org) = sign_in(&app, &acme, neighbor).await;
    let (_, other_org) = sign_in(&app, &globex, foreign).await;
    let (cookie, me) = sign_in(&app, &acme, target).await;
    let current = reference(&me);
    let wrong = [
        reference(&same_org),
        reference(&other_org),
        reference(&previous),
    ];
    assert!(wrong.iter().all(|r| *r != current));
    let notice = &me["notices"]["ai_scoring"];
    let consent = |action| json!({"action": action, "notice_version": notice["version"], "notice_sha256": notice["sha256"]});
    let waiting = format!(
        "/v1/portal/requests/{}/confirm",
        waiting_request(&app, &acme, target).await
    );
    let actions = [
        ("GET", "/v1/portal/export", None, 200),
        (
            "POST",
            "/v1/portal/requests",
            Some(json!({"kind": "human_review", "message": "Review my application."})),
            201,
        ),
        (
            "POST",
            "/v1/portal/requests",
            Some(json!({"kind": "dispute", "message": "Correct my application."})),
            201,
        ),
        (
            "PUT",
            "/v1/portal/consents/ai_scoring",
            Some(consent("grant")),
            200,
        ),
        (
            "PUT",
            "/v1/portal/consents/ai_scoring",
            Some(consent("withdraw")),
            200,
        ),
        (
            "POST",
            waiting.as_str(),
            Some(json!({"confirm": true})),
            200,
        ),
        (
            "POST",
            "/v1/portal/erasure",
            Some(json!({"confirm": true})),
            200,
        ),
    ];
    for (method, path, body, expected) in actions {
        let before = effects(&app, &sender).await;
        let unknown = ats_core::auth::sessions::SessionToken::generate();
        for reference in [None, Some(current)] {
            let unauthenticated = action(
                &app,
                method,
                path,
                unknown.cookie_value(),
                body.clone(),
                reference,
                None,
            )
            .await;
            assert_problem(&unauthenticated, 401, "unauthenticated");
        }
        let mut cross_site =
            unbound_portal_request(method, path, Some(&cookie), body.as_ref(), common::PEER);
        cross_site
            .headers_mut()
            .insert("origin", "https://other.example.com".parse().unwrap());
        let rejected = common::send(&app.router, cross_site).await;
        assert_problem(&rejected, 403, "csrf-rejected");
        assert_eq!(effects(&app, &sender).await, before);
        for wrong_ref in wrong {
            // The application-history export provider reads this table. Hold an incompatible
            // lock: a mismatched reference must return before the provider even tries that read.
            let provider_lock = if path == "/v1/portal/export" {
                let mut tx = testing::tenant_tx(&app.pool, acme.id).await;
                testing::execute_plain(&mut tx, "LOCK TABLE applications IN ACCESS EXCLUSIVE MODE")
                    .await;
                Some(tx)
            } else {
                None
            };
            let response = action(
                &app,
                method,
                path,
                &cookie,
                body.clone(),
                Some(wrong_ref),
                None,
            )
            .await;
            if let Some(tx) = provider_lock {
                tx.commit().await.unwrap();
            }
            assert_conflict(&response, &[current, wrong_ref]);
            for id in [target, neighbor, foreign] {
                assert!(!response.text.contains(&id.to_string()));
            }
            if path == "/v1/portal/export" {
                assert_eq!(response.headers["cache-control"], "private, no-store");
            }
            assert_eq!(effects(&app, &sender).await, before, "{method} {path}");
        }
        for missing in [None, Some("")] {
            let response = action(&app, method, path, &cookie, body.clone(), missing, None).await;
            assert_problem(&response, 422, "validation-failed");
            assert_eq!(effects(&app, &sender).await, before, "{method} {path}");
        }
        let response = action(&app, method, path, &cookie, body, Some(current), None).await;
        assert_eq!(
            response.status, expected,
            "{method} {path}: {}",
            response.text
        );
        if path == "/v1/portal/export" {
            assert_eq!(response.headers["cache-control"], "private, no-store");
            assert!(response.headers.contains_key("content-disposition"));
        }
        if method == "PUT" {
            assert!(response.json()["receipt"].is_object());
        }
        assert_ne!(effects(&app, &sender).await, before, "{method} {path}");
    }
}

#[tokio::test]
async fn reference_conflict_precedes_stale_notice_and_replay_but_recent_sign_in_precedes_reference()
{
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let target = candidate(&app, &acme, "target@example.com").await;
    let (old_cookie, old) = sign_in(&app, &acme, target).await;
    let request = json!({"kind": "human_review", "message": "Review my application."});
    let key = uuid::Uuid::new_v4().to_string();
    // The first request committed, but the caller lost its reply.
    let response = action(
        &app,
        "POST",
        "/v1/portal/requests",
        &old_cookie,
        Some(request.clone()),
        Some(reference(&old)),
        Some(&key),
    )
    .await;
    assert_eq!(response.status, 201);
    let review = response.json()["id"].as_str().unwrap().to_owned();
    drop(response);
    let (cookie, me) = sign_in(&app, &acme, target).await;
    let before = effects(&app, &sender).await;
    let replay = action(
        &app,
        "POST",
        "/v1/portal/requests",
        &cookie,
        Some(request),
        Some(reference(&old)),
        Some(&key),
    )
    .await;
    assert_conflict(&replay, &[reference(&old), reference(&me)]);
    assert_eq!(effects(&app, &sender).await, before);
    let stale = json!({"action":"grant", "notice_version":0, "notice_sha256":"stale"});
    let conflict = action(
        &app,
        "PUT",
        "/v1/portal/consents/ai_scoring",
        &cookie,
        Some(stale.clone()),
        Some(reference(&old)),
        None,
    )
    .await;
    assert_conflict(&conflict, &[reference(&old), reference(&me)]);
    let notice = action(
        &app,
        "PUT",
        "/v1/portal/consents/ai_scoring",
        &cookie,
        Some(stale),
        Some(reference(&me)),
        None,
    )
    .await;
    assert_problem(&notice, 409, "notice-changed");
    // The reference conflict also precedes the confirm route's own rejections by request state
    // and ownership: a review request never waits for an identity check, and an unknown ID is no
    // 404 while the reference is wrong.
    let review_path = format!("/v1/portal/requests/{review}/confirm");
    let stale = action(
        &app,
        "POST",
        &review_path,
        &cookie,
        Some(json!({"confirm": true})),
        Some(reference(&old)),
        None,
    )
    .await;
    assert_conflict(&stale, &[reference(&old), reference(&me)]);
    let not_waiting = action(
        &app,
        "POST",
        &review_path,
        &cookie,
        Some(json!({"confirm": true})),
        Some(reference(&me)),
        None,
    )
    .await;
    assert_problem(&not_waiting, 409, "conflict");
    let unknown = format!("/v1/portal/requests/{}/confirm", uuid::Uuid::new_v4());
    let hidden = action(
        &app,
        "POST",
        &unknown,
        &cookie,
        Some(json!({"confirm": true})),
        Some(reference(&old)),
        None,
    )
    .await;
    assert_conflict(&hidden, &[reference(&old), reference(&me)]);
    let absent = action(
        &app,
        "POST",
        &unknown,
        &cookie,
        Some(json!({"confirm": true})),
        Some(reference(&me)),
        None,
    )
    .await;
    assert_problem(&absent, 404, "not-found");
    app.clock.advance(Duration::from_secs(15 * 60 + 1));
    let erase = action(
        &app,
        "POST",
        "/v1/portal/erasure",
        &cookie,
        Some(json!({"confirm":true})),
        Some(reference(&old)),
        None,
    )
    .await;
    assert_problem(&erase, 403, "recent-sign-in-required");
    assert_eq!(effects(&app, &sender).await, before);
}

#[tokio::test]
async fn non_string_references_are_validated_after_authentication_and_recent_sign_in() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let target = candidate(&app, &acme, "target@example.com").await;
    let (expired_cookie, _) = sign_in(&app, &acme, target).await;
    app.clock.advance(ats_core::portal::SESSION_IDLE_TIMEOUT);
    let (cookie, me) = sign_in(&app, &acme, target).await;
    let unknown = ats_core::auth::sessions::SessionToken::generate();
    let notice = &me["notices"]["ai_scoring"];
    let consent = |action| json!({"action": action, "notice_version": notice["version"], "notice_sha256": notice["sha256"]});
    let confirm = format!("/v1/portal/requests/{}/confirm", uuid::Uuid::new_v4());
    let actions = [
        (
            "POST",
            "/v1/portal/requests",
            json!({"kind": "human_review", "message": "Review my application."}),
        ),
        (
            "POST",
            "/v1/portal/requests",
            json!({"kind": "dispute", "message": "Correct my application."}),
        ),
        ("POST", confirm.as_str(), json!({"confirm": true})),
        ("PUT", "/v1/portal/consents/ai_scoring", consent("grant")),
        ("PUT", "/v1/portal/consents/ai_scoring", consent("withdraw")),
        ("POST", "/v1/portal/erasure", json!({"confirm": true})),
    ];
    let non_strings = [json!(123), json!([]), json!({}), json!(true), Value::Null];
    let before = effects(&app, &sender).await;
    for (method, path, mut body) in actions {
        for invalid in &non_strings {
            body["session_reference"] = invalid.clone();
            for invalid_cookie in [unknown.cookie_value(), expired_cookie.as_str()] {
                let response = action(
                    &app,
                    method,
                    path,
                    invalid_cookie,
                    Some(body.clone()),
                    None,
                    None,
                )
                .await;
                assert_problem(&response, 401, "unauthenticated");
            }
            let mut cross_site =
                unbound_portal_request(method, path, Some(&cookie), Some(&body), common::PEER);
            cross_site
                .headers_mut()
                .insert("origin", "https://other.example.com".parse().unwrap());
            let response = common::send(&app.router, cross_site).await;
            assert_problem(&response, 403, "csrf-rejected");

            let response =
                action(&app, method, path, &cookie, Some(body.clone()), None, None).await;
            assert_problem(&response, 422, "validation-failed");
            assert_eq!(effects(&app, &sender).await, before, "{method} {path}");
        }

        // Other body fields retain normal extraction-time validation.
        body["unexpected"] = json!(true);
        let response = action(
            &app,
            method,
            path,
            unknown.cookie_value(),
            Some(body.clone()),
            None,
            None,
        )
        .await;
        assert_problem(&response, 422, "validation-failed");
        let mut malformed = unbound_portal_request(
            method,
            path,
            Some(unknown.cookie_value()),
            Some(&body),
            common::PEER,
        );
        *malformed.body_mut() = axum::body::Body::from("{");
        let response = common::send(&app.router, malformed).await;
        assert_problem(&response, 400, "malformed-request");
        assert_eq!(effects(&app, &sender).await, before, "{method} {path}");
    }

    app.clock.advance(Duration::from_secs(15 * 60 + 1));
    for invalid in non_strings {
        let response = action(
            &app,
            "POST",
            "/v1/portal/erasure",
            &cookie,
            Some(json!({"confirm": true, "session_reference": invalid})),
            None,
            None,
        )
        .await;
        assert_problem(&response, 403, "recent-sign-in-required");
        assert_eq!(effects(&app, &sender).await, before);
    }
}
