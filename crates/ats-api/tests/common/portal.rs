//! Helpers for the privacy portal tests (consent and privacy spec §7.3, §7.4).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use ats_core::auth::sessions::SessionToken;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, PortalSessionId};
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};

use super::{AuthApp, ORIGIN, TestResponse};

/// The portal cookie's name.
pub const PORTAL_COOKIE: &str = "__Host-talvoro_portal";

// Existing route fixtures keep the binding of the session they created. This lets lock and
// expiry tests submit the action directly, without an extra overview read that could itself block
// or extend the session. Tests of the reference contract use `unbound_portal_request` explicitly.
static SESSION_REFERENCES: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn remember_reference(cookie: &str, reference: String) {
    SESSION_REFERENCES
        .lock()
        .unwrap()
        .insert(cookie.to_owned(), reference);
}

pub fn fixture_reference(cookie: &str) -> Option<String> {
    SESSION_REFERENCES.lock().unwrap().get(cookie).cloned()
}

pub async fn insert_portal_session(
    pool: &sqlx::PgPool,
    organization_id: OrganizationId,
    business_unit_id: BusinessUnitId,
    candidate_id: CandidateId,
    evidence: &str,
    now: jiff::Timestamp,
) -> (PortalSessionId, SessionToken) {
    let (id, token) = ats_core::testing::insert_portal_session(
        pool,
        organization_id,
        business_unit_id,
        candidate_id,
        evidence,
        now,
    )
    .await;
    remember_reference(token.cookie_value(), id.to_string());
    (id, token)
}

/// [`insert_portal_session`] for a candidate who proved their phone.
pub async fn insert_phone_portal_session(
    pool: &sqlx::PgPool,
    organization_id: OrganizationId,
    business_unit_id: BusinessUnitId,
    candidate_id: CandidateId,
    evidence: &str,
    now: jiff::Timestamp,
) -> (PortalSessionId, SessionToken) {
    let (id, token) = ats_core::testing::insert_phone_portal_session(
        pool,
        organization_id,
        business_unit_id,
        candidate_id,
        evidence,
        now,
    )
    .await;
    remember_reference(token.cookie_value(), id.to_string());
    (id, token)
}

/// A request with the reference of its test fixture session on protected actions.
pub fn portal_request(
    method: &str,
    uri: &str,
    portal_token: Option<&str>,
    body: Option<&Value>,
    peer: &str,
) -> Request<Body> {
    let reference = portal_token.and_then(fixture_reference);
    let mut body = body.cloned();
    let action = (method == "PUT" && uri.starts_with("/v1/portal/consents/"))
        || (method == "POST" && matches!(uri, "/v1/portal/requests" | "/v1/portal/erasure"))
        || (method == "POST"
            && uri.starts_with("/v1/portal/requests/")
            && uri.ends_with("/confirm"));
    if let (true, Some(fields), Some(reference)) = (
        action,
        body.as_mut().and_then(Value::as_object_mut),
        &reference,
    ) {
        fields
            .entry("session_reference")
            .or_insert_with(|| json!(reference));
    }
    let mut request = unbound_portal_request(method, uri, portal_token, body.as_ref(), peer);
    if let (true, Some(reference)) = (uri == "/v1/portal/export", reference) {
        request.headers_mut().insert(
            "talvoro-portal-session-reference",
            reference.parse().unwrap(),
        );
    }
    request
}

/// A request with an optional portal cookie, the public `Origin`, the socket peer `peer`, and an
/// optional JSON body.
pub fn unbound_portal_request(
    method: &str,
    uri: &str,
    portal_token: Option<&str>,
    body: Option<&Value>,
    peer: &str,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(axum::http::Method::from_bytes(method.as_bytes()).expect("a method"))
        .uri(uri)
        .header("origin", ORIGIN);
    if let Some(token) = portal_token {
        builder = builder.header("cookie", format!("{PORTAL_COOKIE}={token}"));
    }
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    super::from_peer(request, peer)
}

/// Sends [`portal_request`] from the default peer.
pub async fn portal_call(
    router: &Router,
    method: &str,
    uri: &str,
    portal_token: &str,
    body: Option<Value>,
) -> TestResponse {
    super::send(
        router,
        portal_request(method, uri, Some(portal_token), body.as_ref(), super::PEER),
    )
    .await
}

/// `POST /v1/portal/links` from `peer`, then waits for the work it started after the response.
pub async fn request_link(app: &AuthApp, slug: &str, email: &str, peer: &str) -> TestResponse {
    let body = json!({ "organization_slug": slug, "email": email });
    let response = super::send(
        &app.router,
        portal_request("POST", "/v1/portal/links", None, Some(&body), peer),
    )
    .await;
    app.background.idle().await;
    response
}

/// `POST /v1/portal/sessions` with a link token.
pub async fn redeem(router: &Router, token: &str) -> TestResponse {
    super::send(
        router,
        portal_request(
            "POST",
            "/v1/portal/sessions",
            None,
            Some(&json!({ "token": token })),
            super::PEER,
        ),
    )
    .await
}

impl TestResponse {
    /// The portal session token of a `Set-Cookie: __Host-talvoro_portal=…` response.
    pub fn portal_cookie(&self) -> String {
        let value = self.set_cookie();
        let pair = value.split(';').next().unwrap();
        let token = pair
            .strip_prefix(&format!("{PORTAL_COOKIE}="))
            .expect("the portal cookie");
        assert!(!token.is_empty(), "a portal token: {value}");
        if let Some(reference) = self.json()["session_reference"].as_str() {
            remember_reference(token, reference.to_owned());
        }
        token.to_owned()
    }
}

/// `POST /v1/business-units/{unit}/candidates` as the staff session `token`; the candidate's ID.
pub async fn create_candidate(
    app: &AuthApp,
    token: &str,
    unit: ats_core::ids::BusinessUnitId,
    body: Value,
) -> TestResponse {
    let response = super::call(
        &app.router,
        "POST",
        &format!("/v1/business-units/{unit}/candidates"),
        token,
        Some(body),
    )
    .await;
    app.background.idle().await;
    response
}

/// The portal path of the page that opens a link.
pub fn open_path(slug: &str) -> String {
    format!("/privacy/{slug}/open")
}

/// Starts a correction after the portal operation has authenticated and is waiting for its
/// candidate write lock. A share lock lets authentication finish before the operation blocks.
pub async fn correct_email_during(
    app: &AuthApp,
    org: &super::team::Org,
    candidate: ats_core::ids::CandidateId,
    email: &str,
    request: impl Future<Output = TestResponse>,
) -> TestResponse {
    use ats_core::{repo, testing};

    let mut tx = testing::tenant_tx(&app.pool, org.id).await;
    testing::try_execute(
        &mut tx,
        "SELECT 1 FROM candidates WHERE organization_id = $1 AND id = $2 FOR SHARE",
        org.id.as_uuid(),
        candidate.as_uuid(),
    )
    .await
    .unwrap();
    let pid = testing::backend_pid(&mut tx).await;
    let mut request = std::pin::pin!(request);
    tokio::select! {
        response = &mut request => panic!("portal operation answered before taking its lock: {}", response.status),
        () = testing::until_someone_waits_on(&app.pool, pid) => {}
    }

    let before = repo::candidates::get_for_update(&mut tx, org.unit, candidate)
        .await
        .unwrap()
        .unwrap();
    let mut fields = before.fields().unwrap();
    fields.email = Some(email.to_owned());
    repo::candidates::update(
        &mut tx,
        &ats_core::testing::digest_keys(),
        org.unit,
        candidate,
        &fields,
        before.last_activity_at,
        before.retention_until,
    )
    .await
    .unwrap()
    .unwrap();
    tx.commit().await.unwrap();
    request.await
}

/// Changes the candidate's email while `request` waits for the candidate lock: holds the
/// candidate for update, starts the request, and commits the change once the request waits.
pub async fn change_email_while_waiting(
    app: &AuthApp,
    org: &super::team::Org,
    candidate: ats_core::ids::CandidateId,
    email: &str,
    request: impl Future<Output = TestResponse>,
) -> TestResponse {
    use ats_core::{repo, testing};

    let mut tx = testing::tenant_tx(&app.pool, org.id).await;
    let before = repo::candidates::get_for_update(&mut tx, org.unit, candidate)
        .await
        .unwrap()
        .unwrap();
    let pid = testing::backend_pid(&mut tx).await;
    let mut request = std::pin::pin!(request);
    tokio::select! {
        response = &mut request => panic!("the request answered before taking its lock: {}", response.status),
        () = testing::until_someone_waits_on(&app.pool, pid) => {}
    }
    let mut fields = before.fields().unwrap();
    fields.email = Some(email.to_owned());
    repo::candidates::update(
        &mut tx,
        &ats_core::testing::digest_keys(),
        org.unit,
        candidate,
        &fields,
        before.last_activity_at,
        before.retention_until,
    )
    .await
    .unwrap()
    .unwrap();
    tx.commit().await.unwrap();
    request.await
}
