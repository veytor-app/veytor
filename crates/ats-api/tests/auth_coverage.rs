//! ATS-001 S1 AC 12: every operation outside the §7.1 allowlist returns `401` without
//! credentials.

mod common;

use ats_api::app::{AuthConfig, LayerConfig};
use ats_api::openapi;
use axum::body::Body;
use axum::http::{Method, Request};

/// Spec §7.1: the operations that need no credential. `DELETE /v1/auth/sessions/current` is
/// listed too: AC 7 requires `204` without a session. Routes of later slices join their
/// entries here: the privacy portal's link request, link redemption, and sign-out (consent and
/// privacy spec §7.3), the last also `204` without a session.
const PUBLIC: [(&str, &str); 60] = [
    ("post", "/v1/assessments/current/start"),
    ("put", "/v1/assessments/current/answers/{item_id}"),
    ("post", "/v1/assessments/current/submit"),
    ("get", "/v1/assessments/current"),
    ("get", "/v1/assessments/current/submit-status"),
    // Authenticated by the account's secrets (async screening spec §7.6).
    ("get", "/v1/webhooks/messaging/whatsapp_cloud/{account_id}"),
    ("post", "/v1/webhooks/messaging/whatsapp_cloud/{account_id}"),
    (
        "post",
        "/v1/public/organizations/{organization_slug}/jobs/{job_id}/applications",
    ),
    (
        "get",
        "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-form",
    ),
    (
        "post",
        "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}/talent-pool-submissions",
    ),
    (
        "post",
        "/v1/public/organizations/{organization_slug}/application-codes",
    ),
    ("get", "/v1/interview-room"),
    ("post", "/v1/interview-room/consent"),
    ("post", "/v1/interview-room/opt-out"),
    ("post", "/v1/interview-room/attempts"),
    ("post", "/v1/interview-room/attempts/{attempt_id}/answers"),
    ("post", "/v1/interview-room/attempts/{attempt_id}/end"),
    ("put", "/v1/interview-room/attempts/{attempt_id}/recording"),
    ("get", "/healthz"),
    ("get", "/readyz"),
    ("get", "/openapi.json"),
    ("get", "/v1/files/{token}"),
    ("get", "/v1/export-files/interview-recording/{token}"),
    ("post", "/v1/auth/sessions"),
    ("post", "/v1/auth/sso/start"),
    ("get", "/v1/auth/sso/callback"),
    ("delete", "/v1/auth/sessions/current"),
    ("post", "/v1/auth/password-reset"),
    ("post", "/v1/auth/password-reset/confirm"),
    ("post", "/v1/invitations/lookup"),
    ("post", "/v1/invitations/accept"),
    ("get", "/v1/edition"),
    ("get", "/v1/countries"),
    ("get", "/v1/countries/{country_code}/privacy-profile"),
    ("get", "/v1/countries/{country_code}/job-profile"),
    ("post", "/v1/portal/links"),
    ("post", "/v1/portal/sessions"),
    ("post", "/v1/portal/application-confirmations"),
    ("post", "/v1/portal/codes"),
    ("post", "/v1/portal/codes/verify"),
    ("post", "/v1/portal/codes/recover"),
    ("post", "/v1/portal/codes/select"),
    ("get", "/v1/portal/capabilities"),
    // The link token is the credential (offers spec §7.6).
    ("get", "/v1/offers/current"),
    // The link token is the credential (screening spec §7.13).
    ("get", "/v1/screening/current"),
    // The link token is the credential (interview scheduling spec §7.5).
    ("get", "/v1/scheduling/current"),
    ("get", "/v1/scheduling/current/slots"),
    ("get", "/v1/scheduling/current/calendar.ics"),
    ("post", "/v1/scheduling/current/book"),
    ("post", "/v1/scheduling/current/reschedule"),
    ("post", "/v1/scheduling/current/cancel"),
    ("post", "/v1/offers/current/accept"),
    ("post", "/v1/offers/current/decline"),
    ("delete", "/v1/portal/sessions/current"),
    ("get", "/v1/public/organizations/{organization_slug}/jobs"),
    (
        "get",
        "/v1/public/organizations/{organization_slug}/jobs/{job_id}",
    ),
    (
        "get",
        "/v1/public/organizations/{organization_slug}/jobs/{job_id}/application-form",
    ),
    (
        "get",
        "/v1/public/organizations/{organization_slug}/career-sites",
    ),
    (
        "get",
        "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}",
    ),
    (
        "get",
        "/v1/public/organizations/{organization_slug}/feeds/jobs.xml",
    ),
];

/// The provider sends the user's browser here (interview scheduling spec §7.3), so this
/// operation answers a redirect to the settings page instead of `401`: without a session it
/// reads `result=expired` and stores nothing.
const CALLBACK: &str = "/v1/calendar/oauth/callback";

const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

#[tokio::test]
async fn every_operation_outside_the_allowlist_requires_credentials() {
    let app = common::AuthApp::new().await;
    let doc = serde_json::to_value(openapi::served_document()).unwrap();
    let mut checked = Vec::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        for method in METHODS {
            if item.get(method).is_none()
                || PUBLIC.contains(&(method, path.as_str()))
                || (method == "get" && path == CALLBACK)
            {
                continue;
            }
            let uri = path
                .split('/')
                .map(|s| {
                    if s.starts_with('{') {
                        "00000000-0000-4000-8000-000000000000"
                    } else {
                        s
                    }
                })
                .collect::<Vec<_>>()
                .join("/");
            // A valid `Origin` and body, so only the missing credential can fail the request.
            let request = Request::builder()
                .method(Method::from_bytes(method.to_uppercase().as_bytes()).unwrap())
                .uri(&uri)
                .header("origin", common::ORIGIN)
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap();
            let response = common::send(&app.router, request).await;
            assert_eq!(response.status, 401, "{method} {path}: {}", response.text);
            assert_eq!(
                response.json()["type"],
                "urn:talvoro:problem:unauthenticated",
                "{method} {path}"
            );
            checked.push(format!("{method} {path}"));
        }
    }
    assert!(checked.contains(&"get /v1/me".to_owned()), "{checked:?}");

    assert!(doc["paths"][CALLBACK]["get"].is_object());
    let response = common::get(&app.router, &format!("{CALLBACK}?code=c&state=s")).await;
    assert_eq!(response.status, 303, "{}", response.text);
    assert_eq!(
        response.headers["location"],
        "/settings/calendar?result=expired"
    );
    let stored = ats_core::testing::system_scalar(
        &app.pool,
        "SELECT ((SELECT count(*) FROM calendar_connections)
              + (SELECT count(*) FROM calendar_oauth_requests))::text",
    )
    .await;
    assert_eq!(stored.as_deref(), Some("0"));
}

/// The allowlist names only documented operations, so it cannot hide a route.
#[test]
fn the_allowlist_matches_the_document() {
    let doc = serde_json::to_value(openapi::served_document()).unwrap();
    for (method, path) in PUBLIC {
        assert!(doc["paths"][path][method].is_object(), "{method} {path}");
    }
}

/// Unsafe requests without `PUBLIC_ORIGIN` configured are all rejected: the check fails closed.
#[tokio::test]
async fn without_a_public_origin_every_unsafe_request_is_rejected() {
    let state = common::state(common::unreachable_pool()).with_auth(AuthConfig::default());
    let router = ats_api::app::router(state, LayerConfig::default());
    let request = Request::post("/v1/auth/sessions")
        .header("origin", common::ORIGIN)
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let response = common::send(&router, request).await;
    assert_eq!(response.status, 403, "{}", response.text);
}

#[tokio::test]
async fn edition_is_public_in_the_community_build() {
    let state = common::state(common::unreachable_pool());
    let router = ats_api::app::router(state, LayerConfig::default());
    let request = Request::get("/v1/edition").body(Body::empty()).unwrap();
    let response = common::send(&router, request).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json(), serde_json::json!({"edition": "community"}));
}
