//! The outcome contract of the privacy portal's writes (consent and privacy spec §7.3, §7.5):
//! link issuance under candidate contention, and a retry of a privacy write that never
//! duplicates a request or an audit entry.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::email::RecordingEmailSender;
use ats_core::testing;
use common::portal::{
    create_candidate, open_path, portal_call, portal_request, redeem, request_link,
};
use common::team::{Org, org};
use common::{AuthApp, TestResponse};
use serde_json::{Value, json};

fn unique_email(prefix: &str) -> String {
    format!("{prefix}-{}@example.com", uuid::Uuid::new_v4().simple())
}

async fn candidate(app: &AuthApp, org: &Org, email: &str) -> String {
    let response = create_candidate(
        app,
        &org.owner_token,
        org.unit,
        json!({ "full_name": "Ana Souza", "email": email }),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.text);
    response.json()["id"].as_str().unwrap().to_owned()
}

fn last_token(sender: &RecordingEmailSender) -> String {
    common::team::recorded_token(sender, &open_path("acme"))
}

async fn rows_of(app: &AuthApp, table: &str, needle: &str) -> usize {
    testing::snapshot(&app.pool, table)
        .await
        .iter()
        .filter(|row| row.contains(needle))
        .count()
}

async fn post_with_key(app: &AuthApp, cookie: &str, key: &str, body: &Value) -> TestResponse {
    let mut request = portal_request(
        "POST",
        "/v1/portal/requests",
        Some(cookie),
        Some(body),
        common::PEER,
    );
    request
        .headers_mut()
        .insert("idempotency-key", key.parse().unwrap());
    common::send(&app.router, request).await
}

#[tokio::test]
async fn link_issuance_gives_up_on_a_locked_candidate_and_keeps_the_connection() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let email = unique_email("issuance");
    let id = candidate(&app, &acme, &email).await;
    let sent_before = sender.sent().len();

    let mut settings = app.test_db.settings();
    settings.max_connections = 1;
    let pool = ats_core::db::connect(&settings).await.unwrap();
    // The app's email sender and background tracker on the one connection: issuance runs, and
    // the test can wait for it.
    let router = app.router_on(&pool);
    let mut writer = testing::tenant_tx(&app.pool, acme.id).await;
    testing::try_execute(
        &mut writer,
        "UPDATE candidates SET full_name = 'Updated Name' WHERE organization_id = $1 AND id = $2",
        acme.id.as_uuid(),
        uuid::Uuid::parse_str(&id).unwrap(),
    )
    .await
    .expect("lock the candidate for writing");

    // On one connection the lock wait lasts 1 ms, too short to watch in the database: the log
    // of the background work says that it reached the locked candidate.
    let logs = common::CapturedLogs::default();
    let guard = logs.install();
    let body = json!({ "organization_slug": "acme", "email": email });
    tokio::time::timeout(Duration::from_secs(30), async {
        let response = common::send(
            &router,
            portal_request("POST", "/v1/portal/links", None, Some(&body), common::PEER),
        )
        .await;
        // The public answer is the uniform one; the work goes on in the background.
        assert_eq!(response.status, 202, "{}", response.text);
        // The candidate stays locked: issuance gives up at its own bound.
        app.background.idle().await;
        // The only connection is back in the pool.
        let ready = common::get(&router, "/readyz").await;
        assert_eq!(ready.status, 200, "{}", ready.text);
    })
    .await
    .expect("issuance does not keep its connection past the lock bound");
    drop(guard);
    let logs = logs.contents();
    assert!(logs.contains("a lock was not granted in time"), "{logs}");
    assert_eq!(sender.sent().len(), sent_before, "no email was sent");
    assert_eq!(
        rows_of(&app, "portal_links", &id).await,
        1,
        "only the notice link"
    );
    writer.commit().await.unwrap();

    // Issuance works again once the candidate is free.
    let again = request_link(&app, "acme", &email, "203.0.113.9").await;
    assert_eq!(again.status, 202, "{}", again.text);
    assert_eq!(sender.sent().len(), sent_before + 1);
    assert_eq!(rows_of(&app, "portal_links", &id).await, 2);
}

#[tokio::test]
async fn a_retried_privacy_request_is_stored_once_with_one_audit_entry() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate(&app, &acme, &unique_email("retry")).await;
    let opened = redeem(&app.router, &last_token(&sender)).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.portal_cookie();
    let body = json!({ "kind": "dispute", "message": "Please check my record." });
    let key = uuid::Uuid::new_v4().to_string();

    let first = post_with_key(&app, &cookie, &key, &body).await;
    assert_eq!(first.status, 201, "{}", first.text);
    // The client never saw that answer, and sends the same submission again.
    let replay = post_with_key(&app, &cookie, &key, &body).await;
    assert_eq!(replay.status, 200, "{}", replay.text);
    assert_eq!(replay.json()["id"], first.json()["id"]);
    assert_ne!(
        first.json()["id"],
        key.as_str(),
        "the request ID stays server-generated"
    );
    assert_eq!(rows_of(&app, "privacy_requests", &id).await, 1);
    assert_eq!(
        rows_of(&app, "audit_logs", "privacy_request.created").await,
        1,
        "one audit entry"
    );

    // The key names this submission only.
    let other = json!({ "kind": "dispute", "message": "A different message." });
    let reused = post_with_key(&app, &cookie, &key, &other).await;
    common::team::assert_problem(&reused, 409, "conflict");
    let fresh = post_with_key(&app, &cookie, &uuid::Uuid::new_v4().to_string(), &other).await;
    assert_eq!(fresh.status, 201, "{}", fresh.text);
    assert_eq!(rows_of(&app, "privacy_requests", &id).await, 2);

    let malformed = post_with_key(&app, &cookie, "not-a-uuid", &body).await;
    common::team::assert_problem(&malformed, 422, "validation-failed");
}

#[tokio::test]
async fn a_retried_erasure_records_nothing_twice() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate(&app, &acme, &unique_email("erasure")).await;
    let opened = redeem(&app.router, &last_token(&sender)).await;
    let cookie = opened.portal_cookie();
    let body = json!({ "confirm": true });

    let erased = portal_call(
        &app.router,
        "POST",
        "/v1/portal/erasure",
        &cookie,
        Some(body.clone()),
    )
    .await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    let completed = rows_of(&app, "audit_logs", "erasure.completed").await;
    let requests = rows_of(&app, "privacy_requests", &id).await;
    assert_eq!(requests, 1);

    // A client that lost the answer retries: the session ended with the erasure, so it learns
    // that the erasure was recorded, and nothing is recorded again.
    let retry = portal_call(
        &app.router,
        "POST",
        "/v1/portal/erasure",
        &cookie,
        Some(body),
    )
    .await;
    common::team::assert_problem(&retry, 401, "unauthenticated");
    assert_eq!(
        rows_of(&app, "audit_logs", "erasure.completed").await,
        completed
    );
    assert_eq!(rows_of(&app, "privacy_requests", &id).await, requests);
}

#[tokio::test]
async fn an_idempotency_key_never_reaches_another_organizations_requests() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let beta = org(&app, "beta").await;
    candidate(&app, &acme, &unique_email("acme-key")).await;
    let acme_cookie = redeem(&app.router, &last_token(&sender))
        .await
        .portal_cookie();
    let response = create_candidate(
        &app,
        &beta.owner_token,
        beta.unit,
        json!({ "full_name": "Bo Souza", "email": unique_email("beta-key") }),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.text);
    let beta_token = common::team::recorded_token(&sender, &open_path("beta"));
    let beta_cookie = redeem(&app.router, &beta_token).await.portal_cookie();

    let body = json!({ "kind": "dispute", "message": "Please check my record." });
    let key = uuid::Uuid::new_v4().to_string();
    let first = post_with_key(&app, &acme_cookie, &key, &body).await;
    assert_eq!(first.status, 201, "{}", first.text);
    // Another organization picks the same key: it is its own submission, not a conflict that
    // would reveal the first organization's request.
    let second = post_with_key(&app, &beta_cookie, &key, &body).await;
    assert_eq!(second.status, 201, "{}", second.text);
    assert_ne!(first.json()["id"], second.json()["id"]);
    assert_ne!(first.json()["id"], key.as_str());
}
