//! The shared OIDC configuration endpoints apply edition, Origin, and owner checks in order.

mod common;

use std::sync::Arc;

use ats_api::app::{AppState, AuthConfig, LayerConfig, router};
use ats_core::ai::{BoxFuture, clock::ManualClock};
use ats_core::auth::OrgRole;
use ats_core::extensions::sso::{
    AuthorizationEndpoint, DiscoveryError, DiscoveryMode, SsoProvider,
};
use ats_core::secret::Secret;
use ats_core::secrets::SecretKeys;
use ats_core::testing::{self, TestDatabase};
use serde_json::json;

const PATH: &str = "/v1/sso/oidc";

fn state(pool: sqlx::PgPool) -> AppState {
    common::state(pool)
        .with_clock(Arc::new(ManualClock::new(common::start_time())))
        .with_auth(AuthConfig {
            public_origin: Some(common::ORIGIN.to_owned()),
            ..AuthConfig::default()
        })
}

async fn setup() -> (TestDatabase, sqlx::PgPool, String, String) {
    let database = TestDatabase::create().await;
    let pool = ats_core::db::connect(&database.settings()).await.unwrap();
    ats_core::db::migrate(&pool).await.unwrap();
    let (org, _) = testing::create_organization(&pool, "sso-config").await;
    let owner = testing::insert_user(&pool, org, "owner@example.com", OrgRole::Owner, None).await;
    let admin = testing::insert_user(&pool, org, "admin@example.com", OrgRole::Admin, None).await;
    let owner = common::session_for(&pool, org, owner).await;
    let admin = common::session_for(&pool, org, admin).await;
    (database, pool, owner, admin)
}

async fn admin_bearer(app: &axum::Router, owner: &str) -> String {
    let created = common::call(
        app,
        "POST",
        "/v1/api-keys",
        owner,
        Some(json!({ "name": "OIDC permission test", "grant": { "role": "admin" } })),
    )
    .await;
    assert_eq!(created.status, 201);
    format!("Bearer {}", created.json()["key"].as_str().unwrap())
}

async fn call_config_as_key(
    app: &axum::Router,
    method: &str,
    bearer: &str,
) -> common::TestResponse {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(PATH)
        .header("authorization", bearer)
        .body(axum::body::Body::empty())
        .unwrap();
    common::send(app, request).await
}

#[tokio::test]
async fn community_configuration_routes_authenticate_without_writing() {
    let (_db, pool, owner, admin) = setup().await;
    let app = router(state(pool.clone()), LayerConfig::default());
    let bearer = admin_bearer(&app, &owner).await;
    let sessions_before = testing::snapshot(&pool, "sessions").await;
    let keys_before = testing::snapshot(&pool, "api_keys").await;
    for method in ["GET", "PUT", "DELETE"] {
        let request = common::session_request(method, PATH, None, None);
        let response = common::send(&app, request).await;
        assert_eq!(response.status, 401, "{method}: {}", response.text);
        for session in [&owner, &admin] {
            let response = common::call(&app, method, PATH, session, None).await;
            assert_eq!(response.status, 403, "{method}: {}", response.text);
            assert_eq!(
                response.json()["type"],
                "urn:talvoro:problem:enterprise-feature"
            );
        }
    }
    for method in ["GET", "PUT", "DELETE"] {
        let response = call_config_as_key(&app, method, &bearer).await;
        assert_eq!(response.status, 403, "{method}: {}", response.text);
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:enterprise-feature"
        );
    }
    assert_eq!(testing::snapshot(&pool, "api_keys").await, keys_before);
    assert_eq!(testing::snapshot(&pool, "sessions").await, sessions_before);
    assert!(
        testing::snapshot(&pool, "sso_oidc_configurations")
            .await
            .is_empty()
    );
    pool.close().await;
}

#[derive(Debug)]
struct TestProvider;

impl SsoProvider for TestProvider {
    fn discover<'a>(
        &'a self,
        _issuer: &'a str,
        _mode: DiscoveryMode,
        _now: jiff::Timestamp,
    ) -> BoxFuture<'a, Result<AuthorizationEndpoint, DiscoveryError>> {
        Box::pin(async { Ok("https://identity.example.com/authorize".parse().unwrap()) })
    }
}

#[tokio::test]
async fn owner_can_round_trip_configuration_without_exposing_the_secret() {
    let (_db, pool, owner, admin) = setup().await;
    let state = state(pool.clone());
    let mut extensions = state.extensions.clone();
    extensions.edition = ats_core::extensions::Edition::Enterprise;
    extensions.sso_provider = Some(Arc::new(TestProvider));
    let keys = SecretKeys::parse(&Secret::new(
        "1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
    ))
    .unwrap();
    let app = router(
        state
            .with_extensions(extensions)
            .with_secrets(Arc::new(keys)),
        LayerConfig::default(),
    );
    let bearer = admin_bearer(&app, &owner).await;
    for method in ["GET", "PUT", "DELETE"] {
        let response = call_config_as_key(&app, method, &bearer).await;
        assert_eq!(response.status, 403, "{method}: {}", response.text);
        assert_eq!(response.json()["type"], "urn:talvoro:problem:forbidden");
    }
    let mut input = json!({
        "issuer": "https://identity.example.com/",
        "client_id": "client",
        "client_secret": "synthetic-oidc-secret",
        "allowed_email_domains": ["EXAMPLE.COM.", "example.com"],
        "enabled": true,
    });
    assert_eq!(
        common::call(&app, "GET", PATH, &owner, None).await.status,
        404
    );
    assert_eq!(
        common::call(&app, "PUT", PATH, &admin, Some(input.clone()))
            .await
            .status,
        403
    );
    let response = common::call(&app, "PUT", PATH, &owner, Some(input.clone())).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert!(!response.text.contains("synthetic-oidc-secret"));
    assert_eq!(response.json()["client_secret_set"], true);
    assert_eq!(
        response.json()["allowed_email_domains"],
        json!(["example.com"])
    );
    assert_eq!(
        response.json()["redirect_uri"],
        format!("{}/v1/auth/sso/callback", common::ORIGIN)
    );
    let read = common::call(&app, "GET", PATH, &owner, None).await;
    assert_eq!(read.json(), response.json());

    input.as_object_mut().unwrap().remove("client_secret");
    input["enabled"] = false.into();
    let changed = common::call(&app, "PUT", PATH, &owner, Some(input.clone())).await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    assert_eq!(changed.json()["enabled"], false);
    input["issuer"] = "https://another.example.com/".into();
    let rejected = common::call(&app, "PUT", PATH, &owner, Some(input)).await;
    assert_eq!(rejected.status, 422, "{}", rejected.text);
    assert_eq!(
        rejected.json()["errors"][0]["code"],
        "client_secret.required"
    );
    for _ in 0..2 {
        assert_eq!(
            common::call(&app, "DELETE", PATH, &owner, None)
                .await
                .status,
            204
        );
    }
    pool.close().await;
}

#[tokio::test]
async fn community_start_applies_origin_before_the_edition_gate() {
    let state = state(common::unreachable_pool());
    let app = router(state, LayerConfig::default());
    let uri = "/v1/auth/sso/start";
    let request = axum::http::Request::post(uri)
        .body(axum::body::Body::empty())
        .unwrap();
    let response = common::send(&app, request).await;
    assert_eq!(response.status, 403);
    assert_eq!(response.json()["type"], "urn:talvoro:problem:csrf-rejected");

    let request = common::session_request("POST", uri, None, None);
    let response = common::send(&app, request).await;
    assert_eq!(response.status, 403);
    assert_eq!(
        response.json()["type"],
        "urn:talvoro:problem:enterprise-feature"
    );
}

#[tokio::test]
async fn start_checks_the_domain_without_looking_up_a_user_and_returns_the_browser_flow() {
    let (_db, pool, owner, _) = setup().await;
    let state = state(pool.clone());
    let mut extensions = state.extensions.clone();
    extensions.edition = ats_core::extensions::Edition::Enterprise;
    extensions.sso_provider = Some(Arc::new(TestProvider));
    let keys = SecretKeys::parse(&Secret::new(
        "1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
    ))
    .unwrap();
    let app = router(
        state
            .with_extensions(extensions)
            .with_secrets(Arc::new(keys)),
        LayerConfig::default(),
    );
    let config = json!({
        "issuer": "https://identity.example.com/",
        "client_id": "client",
        "client_secret": "synthetic-oidc-secret",
        "allowed_email_domains": ["example.com"],
        "enabled": true,
    });
    assert_eq!(
        common::call(&app, "PUT", PATH, &owner, Some(config))
            .await
            .status,
        200
    );
    let uri = "/v1/auth/sso/start";
    let start = json!({
        "organization_slug": "sso-config",
        "email": "UNKNOWN@EXAMPLE.COM",
        "redirect": "/jobs",
    });
    let request = common::session_request("POST", uri, None, Some(&start));
    let response = common::send(&app, request).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let body = response.json();
    let authorization_url = body["authorization_url"].as_str().unwrap();
    assert!(authorization_url.starts_with("https://identity.example.com/authorize?"));
    for parameter in [
        "response_type=code",
        "client_id=client",
        "scope=openid+email+profile",
        "state=",
        "nonce=",
        "code_challenge=",
        "code_challenge_method=S256",
        "login_hint=unknown%40example.com",
        "redirect_uri=https%3A%2F%2Fats.veytor.test%2Fv1%2Fauth%2Fsso%2Fcallback",
    ] {
        assert!(authorization_url.contains(parameter), "{authorization_url}");
    }
    let cookie = response.set_cookie();
    assert!(cookie.starts_with("__Host-talvoro_sso="));
    for attribute in [
        "; HttpOnly",
        "; Secure",
        "; SameSite=Lax",
        "; Path=/",
        "; Max-Age=600",
    ] {
        assert!(cookie.contains(attribute), "{cookie}");
    }
    assert!(!cookie.contains("; Domain="));

    let mut rejected = start.clone();
    rejected["email"] = "unknown@elsewhere.example".into();
    let request = common::session_request("POST", uri, None, Some(&rejected));
    let response = common::send(&app, request).await;
    assert_eq!(response.status, 400, "{}", response.text);
    assert_eq!(
        response.json()["type"],
        "urn:talvoro:problem:sso-not-available"
    );
    for _ in 1..50 {
        let request = common::session_request("POST", uri, None, Some(&rejected));
        assert_eq!(common::send(&app, request).await.status, 400);
    }
    let request = common::session_request("POST", uri, None, Some(&rejected));
    let throttled = common::send(&app, request).await;
    assert_eq!(throttled.status, 429);
    assert!(throttled.headers.contains_key("retry-after"));
    assert_eq!(testing::snapshot(&pool, "sso_sign_in_flows").await.len(), 1);
    pool.close().await;
}
