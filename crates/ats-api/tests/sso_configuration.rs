//! The shared OIDC configuration endpoints apply edition, Origin, and owner checks in order.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_api::app::{AppState, AuthConfig, LayerConfig, router};
use ats_core::ai::{BoxFuture, clock::ManualClock};
use ats_core::auth::OrgRole;
use ats_core::extensions::sso::{
    AuthorizationEndpoint, CodeExchange, DiscoveryError, DiscoveryMode, ExchangeError, SsoProvider,
    VerifiedIdentity,
};
use ats_core::secret::Secret;
use ats_core::secrets::SecretKeys;
use ats_core::testing::{self, TestDatabase};
use serde_json::json;
use sha2::{Digest, Sha256};

const PATH: &str = "/v1/sso/oidc";

// One subscriber for this test binary so parallel tests share tracing's callsite cache.
fn logs() -> &'static common::CapturedLogs {
    static LOGS: std::sync::OnceLock<common::CapturedLogs> = std::sync::OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = common::CapturedLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .finish();
        tracing::subscriber::set_global_default(subscriber).unwrap();
        logs
    })
}

fn state(pool: sqlx::PgPool) -> AppState {
    logs();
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
    fn available(
        &self,
        _organization: ats_core::ids::OrganizationId,
        _now: jiff::Timestamp,
    ) -> bool {
        true
    }
    fn discover<'a>(
        &'a self,
        issuer: &'a str,
        mode: DiscoveryMode,
        _now: jiff::Timestamp,
    ) -> BoxFuture<'a, Result<AuthorizationEndpoint, DiscoveryError>> {
        Box::pin(async move {
            match issuer {
                "https://private.example.com/" => Err(DiscoveryError::PrivateAddress),
                "https://unreachable.example.com/" => Err(DiscoveryError::Unreachable),
                "https://offline-at-start.example.com/" if mode == DiscoveryMode::Cached => {
                    Err(DiscoveryError::Unreachable)
                }
                "https://invalid.example.com/" => Err(DiscoveryError::InvalidDiscovery),
                _ => Ok("https://identity.example.com/authorize".parse().unwrap()),
            }
        })
    }

    fn exchange<'a>(
        &'a self,
        request: CodeExchange<'a>,
    ) -> BoxFuture<'a, Result<VerifiedIdentity, ExchangeError>> {
        Box::pin(async move {
            assert_eq!(request.issuer, "https://identity.example.com/");
            assert_eq!(request.client_id, "client");
            assert_eq!(request.client_secret, "synthetic-oidc-secret");
            assert_eq!(
                request.redirect_uri,
                format!("{}/v1/auth/sso/callback", common::ORIGIN)
            );
            let (email, email_verified) = match request.code {
                "valid-code" => (Some("OWNER@EXAMPLE.COM"), Some(true)),
                "email-unverified" => (Some("owner@example.com"), Some(false)),
                "email-missing" => (None, None),
                "domain-mismatch" => (Some("owner@outside.example"), None),
                "no-active-account" => (Some("no-account@example.com"), None),
                "deactivated-account" => (Some("deactivated@example.com"), None),
                "bad-id-token" => return Err(ExchangeError::IdTokenInvalid),
                "wrong-nonce" => return Err(ExchangeError::NonceMismatch),
                _ => return Err(ExchangeError::TokenExchangeFailed),
            };
            Ok(VerifiedIdentity {
                email: email.map(str::to_owned),
                email_verified,
            })
        })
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
    let before = testing::snapshot(&pool, "sso_oidc_configurations").await;
    for (field, replacement) in [
        ("issuer", "https://another.example.com/"),
        ("client_id", "replacement-client"),
    ] {
        let mut replacement_input = input.clone();
        replacement_input[field] = replacement.into();
        let rejected = common::call(&app, "PUT", PATH, &owner, Some(replacement_input)).await;
        assert_eq!(rejected.status, 422, "{}", rejected.text);
        let body = rejected.json();
        assert_eq!(body["errors"][0]["pointer"], "/client_secret");
        assert_eq!(body["errors"][0]["code"], "client_secret.required");
        assert_eq!(
            testing::snapshot(&pool, "sso_oidc_configurations").await,
            before
        );
    }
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
    response.assert_sets_and_clears_old("sso");
    let cookie = response.set_cookie();
    assert!(cookie.starts_with("__Host-veytor_sso="));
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
    let cookie_value = cookie
        .split(';')
        .next()
        .unwrap()
        .strip_prefix("__Host-veytor_sso=")
        .unwrap();
    let flow = ats_core::auth::sso::FlowCookie::parse(cookie_value).unwrap();
    let authorization: AuthorizationEndpoint = authorization_url.parse().unwrap();
    let parameters: std::collections::BTreeMap<_, _> = authorization.query_pairs().collect();
    assert_eq!(parameters["state"], flow.state());
    assert_eq!(parameters["nonce"], flow.nonce());
    assert_eq!(parameters["code_challenge"], flow.pkce_challenge());
    let rows = testing::snapshot(&pool, "sso_sign_in_flows").await;
    let [row] = rows.as_slice() else {
        panic!("the browser flow must create exactly one row");
    };
    let persisted: serde_json::Value = serde_json::from_str(row).unwrap();
    let expected_lookup = Sha256::new()
        .chain_update(b"veytor-sso-flow\0")
        .chain_update(cookie_value.as_bytes())
        .finalize();
    let expected_lookup_hex: String = expected_lookup
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(persisted["lookup_key"], format!("\\x{expected_lookup_hex}"));
    for sensitive in [
        cookie_value,
        &flow.state(),
        &flow.nonce(),
        &flow.pkce_verifier(),
    ] {
        assert!(
            !row.contains(sensitive),
            "the persisted flow contains a secret"
        );
    }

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

#[tokio::test]
async fn start_rejects_unavailable_organizations_without_disclosing_the_reason() {
    let (_db, pool, owner, _) = setup().await;
    let (app, _) = configured_callback_app(&pool, &owner).await;
    testing::create_organization(&pool, "no-sso-config").await;
    let start = |slug: &str, email: &str, redirect: &str| {
        common::session_request(
            "POST",
            "/v1/auth/sso/start",
            None,
            Some(&json!({"organization_slug": slug, "email": email, "redirect": redirect})),
        )
    };
    let outside_domain = common::send(&app, start("sso-config", "user@outside.example", "/")).await;
    assert_eq!(outside_domain.status, 400);
    let mut expected = outside_domain.json();
    assert_eq!(expected["type"], "urn:talvoro:problem:sso-not-available");
    expected.as_object_mut().unwrap().remove("trace_id");

    let mut configuration = json!({
        "issuer": "https://offline-at-start.example.com/",
        "client_id": "client",
        "client_secret": "synthetic-oidc-secret",
        "allowed_email_domains": ["example.com"],
        "enabled": false,
    });
    let saved = common::call(&app, "PUT", PATH, &owner, Some(configuration.clone())).await;
    assert_eq!(saved.status, 200, "{}", saved.text);
    for slug in ["unknown-sso-org", "no-sso-config", "sso-config"] {
        let response = common::send(&app, start(slug, "user@example.com", "/")).await;
        assert_eq!(response.status, 400, "{slug}: {}", response.text);
        let mut actual = response.json();
        actual.as_object_mut().unwrap().remove("trace_id");
        assert_eq!(actual, expected);
        assert!(!response.headers.contains_key("set-cookie"));
    }

    configuration["enabled"] = true.into();
    let saved = common::call(&app, "PUT", PATH, &owner, Some(configuration)).await;
    assert_eq!(saved.status, 200, "{}", saved.text);
    for redirect in [
        "//outside.example",
        r"/\outside.example",
        "https://outside.example",
        "/a/../b",
        "/./a",
        "/%2foutside.example",
        "/%5Coutside.example",
    ] {
        let response = common::send(&app, start("sso-config", "user@example.com", redirect)).await;
        assert_eq!(response.status, 422, "{redirect}: {}", response.text);
        let body = response.json();
        assert_eq!(body["errors"][0]["pointer"], "/redirect");
        assert_eq!(body["errors"][0]["code"], "redirect.invalid");
        assert!(!response.headers.contains_key("set-cookie"));
    }
    let unavailable = common::send(&app, start("sso-config", "user@example.com", "/")).await;
    assert_eq!(unavailable.status, 502, "{}", unavailable.text);
    assert_eq!(
        unavailable.json()["type"],
        "urn:talvoro:problem:sso-provider-unavailable"
    );
    assert!(!unavailable.headers.contains_key("set-cookie"));
    assert!(
        testing::snapshot(&pool, "sso_sign_in_flows")
            .await
            .is_empty()
    );
    pool.close().await;
}

#[tokio::test]
async fn start_rejects_a_client_secret_encrypted_for_another_organization() {
    let (_db, pool, owner, _) = setup().await;
    let (app, _) = configured_callback_app(&pool, &owner).await;
    let (source, _) = testing::create_organization(&pool, "sso-secret-source").await;
    let source_owner =
        testing::insert_user(&pool, source, "other@example.com", OrgRole::Owner, None).await;
    let source_owner = common::session_for(&pool, source, source_owner).await;
    let (source_app, _) = configured_callback_app(&pool, &source_owner).await;
    drop(source_app);

    let session = ats_core::auth::sessions::SessionToken::from_cookie_value(&owner).unwrap();
    let target = ats_core::auth::sessions::resolve(&pool, &session, common::start_time())
        .await
        .unwrap()
        .unwrap()
        .0
        .organization_id();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let ciphertext: Vec<u8> = sqlx::query_scalar(
        "SELECT client_secret_ciphertext FROM sso_oidc_configurations WHERE organization_id = $1",
    )
    .bind(source.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let secret = b"synthetic-oidc-secret";
    assert!(
        ciphertext
            .windows(secret.len())
            .all(|bytes| bytes != secret),
        "the database stored the plaintext client secret"
    );
    sqlx::query(
        "UPDATE sso_oidc_configurations SET client_secret_ciphertext = $2 WHERE organization_id = $1",
    )
    .bind(target.as_uuid())
    .bind(ciphertext)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let response = common::send(
        &app,
        common::session_request(
            "POST",
            "/v1/auth/sso/start",
            None,
            Some(&json!({
                "organization_slug": "sso-config",
                "email": "owner@example.com",
            })),
        ),
    )
    .await;
    assert_eq!(response.status, 502, "{}", response.text);
    assert_eq!(
        response.json()["type"],
        "urn:talvoro:problem:sso-provider-unavailable"
    );
    assert!(!response.headers.contains_key("set-cookie"));
    assert!(
        testing::snapshot(&pool, "sso_sign_in_flows")
            .await
            .is_empty()
    );
    let target = target.to_string();
    let output = logs().contents();
    assert!(output.lines().any(|line| {
        line.contains("sso.start.failed")
            && line.contains("client_secret_unavailable")
            && line.contains(&target)
    }));
    assert!(!output.contains("synthetic-oidc-secret"));
    pool.close().await;
}

#[tokio::test]
async fn callback_applies_the_edition_gate_and_clears_missing_enterprise_flows() {
    let uri = "/v1/auth/sso/callback?code=synthetic-code&state=synthetic-state";
    let community = router(state(common::unreachable_pool()), LayerConfig::default());
    let request = axum::http::Request::get(uri)
        .body(axum::body::Body::empty())
        .unwrap();
    let disabled = common::send(&community, request).await;
    assert_eq!(disabled.status, 403);
    assert_eq!(
        disabled.json()["type"],
        "urn:talvoro:problem:enterprise-feature"
    );

    let state = state(common::unreachable_pool());
    let mut extensions = state.extensions.clone();
    extensions.edition = ats_core::extensions::Edition::Enterprise;
    extensions.sso_provider = Some(Arc::new(TestProvider));
    let app = router(state.with_extensions(extensions), LayerConfig::default());
    let request = axum::http::Request::get(uri)
        .body(axum::body::Body::empty())
        .unwrap();
    let expired = common::send(&app, request).await;
    assert_eq!(expired.status, 303);
    assert_eq!(
        expired.headers["location"],
        "/auth/sign-in?sso_error=expired"
    );
    expired.assert_clears("sso");
    assert!(expired.text.is_empty());
}

#[tokio::test]
async fn callback_rotates_the_browser_session_and_refuses_replay() {
    assert_session_rotation(false).await;
}

#[tokio::test]
async fn callback_replaces_a_session_from_another_organization() {
    assert_session_rotation(true).await;
}

async fn assert_session_rotation(previous_tenant_differs: bool) {
    let (_db, pool, owner, _) = setup().await;
    let (other_org, _) = testing::create_organization(&pool, "other-sso-org").await;
    let other_user =
        testing::insert_user(&pool, other_org, "owner@example.com", OrgRole::Owner, None).await;
    let old_session = if previous_tenant_differs {
        common::session_for(&pool, other_org, other_user).await
    } else {
        owner.clone()
    };
    let (app, _) = configured_callback_app(&pool, &owner).await;
    let expected_identity = common::call(&app, "GET", "/v1/me", &owner, None)
        .await
        .json();
    let (flow_cookie, state) = begin_callback(&app).await;
    let callback_request = || {
        callback_request(
            &format!("code=valid-code&state={state}"),
            &flow_cookie,
            &old_session,
        )
    };

    let callback = common::send(&app, callback_request()).await;
    assert_eq!(callback.status, 303);
    assert_eq!(callback.headers["location"], "/jobs?view=mine");
    assert!(callback.text.is_empty());
    let mut cookies = callback.headers.get_all("set-cookie").iter();
    for _ in ["new name", "1.0.0 name"] {
        let cleared = cookies.next().unwrap().to_str().unwrap();
        assert!(cleared.contains("Max-Age=0"), "{cleared}");
    }
    let session = cookies
        .next()
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("__Host-veytor_session=")
        .unwrap();
    let (session, attributes) = session.split_once(';').unwrap();
    assert_eq!(attributes, " HttpOnly; Secure; SameSite=Lax; Path=/");
    assert_eq!(
        cookies.next().unwrap(),
        "__Host-talvoro_session=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0"
    );
    assert!(cookies.next().is_none());
    assert_ne!(session, old_session);
    assert_eq!(
        common::call(&app, "GET", "/v1/me", &old_session, None)
            .await
            .status,
        401
    );
    let me = common::call(&app, "GET", "/v1/me", session, None).await;
    assert_eq!(me.status, 200);
    assert_eq!(me.json()["user"]["id"], expected_identity["user"]["id"]);
    assert_ne!(me.json()["user"]["id"], other_user.as_uuid().to_string());
    let users = testing::snapshot(&pool, "users").await;
    let user_id = &expected_identity["user"]["id"];
    assert!(users.iter().any(|row| {
        let row: serde_json::Value = serde_json::from_str(row).unwrap();
        row["id"] == *user_id && row["last_sign_in_at"].is_string()
    }));

    let replay = common::send(&app, callback_request()).await;
    assert_eq!(replay.status, 303);
    assert_eq!(
        replay.headers["location"],
        "/auth/sign-in?sso_error=expired"
    );
    replay.assert_clears("sso");
    pool.close().await;
}

async fn configured_callback_app(
    pool: &sqlx::PgPool,
    owner: &str,
) -> (axum::Router, Arc<ManualClock>) {
    let clock = Arc::new(ManualClock::new(common::start_time()));
    let state = state(pool.clone()).with_clock(clock.clone());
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
    assert_eq!(
        common::call(
            &app,
            "PUT",
            PATH,
            owner,
            Some(json!({
                "issuer": "https://identity.example.com/",
                "client_id": "client",
                "client_secret": "synthetic-oidc-secret",
                "allowed_email_domains": ["example.com"],
                "enabled": true,
            })),
        )
        .await
        .status,
        200
    );
    (app, clock)
}

async fn begin_callback(app: &axum::Router) -> (String, String) {
    let start = common::send(
        app,
        common::session_request(
            "POST",
            "/v1/auth/sso/start",
            None,
            Some(&json!({
                "organization_slug": "sso-config",
                "email": "owner@example.com",
                "redirect": "/jobs?view=mine",
            })),
        ),
    )
    .await;
    assert_eq!(start.status, 200);
    let body = start.json();
    let authorization: AuthorizationEndpoint =
        body["authorization_url"].as_str().unwrap().parse().unwrap();
    let state = authorization
        .query_pairs()
        .find(|(name, _)| name == "state")
        .unwrap()
        .1
        .into_owned();
    let cookie = start.set_cookie().split(';').next().unwrap().to_owned();
    (cookie, state)
}

fn callback_request(
    query: &str,
    flow_cookie: &str,
    session: &str,
) -> axum::http::Request<axum::body::Body> {
    axum::http::Request::get(format!("/v1/auth/sso/callback?{query}"))
        .header(
            "cookie",
            format!(
                "{flow_cookie}; __Host-veytor_session={session}; __Host-talvoro_session={session}"
            ),
        )
        .body(axum::body::Body::empty())
        .unwrap()
}

fn assert_callback_failure(response: common::TestResponse, result: &str) {
    assert_eq!(response.status, 303);
    assert_eq!(
        response.headers["location"],
        format!("/auth/sign-in?sso_error={result}")
    );
    assert_eq!(response.headers["referrer-policy"], "no-referrer");
    assert!(response.text.is_empty());
    response.assert_clears("sso");
}

#[tokio::test]
async fn callback_failures_leave_the_existing_browser_session_untouched() {
    let (_db, pool, owner, _) = setup().await;

    let (app, clock) = configured_callback_app(&pool, &owner).await;
    let session = ats_core::auth::sessions::SessionToken::from_cookie_value(&owner).unwrap();
    let principal = ats_core::auth::sessions::resolve(&pool, &session, common::start_time())
        .await
        .unwrap()
        .unwrap()
        .0;
    let deactivated = testing::insert_user(
        &pool,
        principal.organization_id(),
        "deactivated@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    testing::set_user_status(&pool, deactivated, ats_core::auth::UserStatus::Deactivated).await;
    let sessions_before = testing::snapshot(&pool, "sessions").await;
    for (query, result) in [
        ("error=access_denied", "cancelled"),
        ("error=server_error", "failed"),
        ("code=invalid-code", "failed"),
        ("code=bad-id-token", "failed"),
        ("code=wrong-nonce", "failed"),
        ("code=email-missing", "no_account"),
        ("code=email-unverified", "no_account"),
        ("code=domain-mismatch", "no_account"),
        ("code=no-active-account", "no_account"),
        ("code=deactivated-account", "no_account"),
    ] {
        let (cookie, state) = begin_callback(&app).await;
        let request = callback_request(&format!("{query}&state={state}"), &cookie, &owner);
        assert_callback_failure(common::send(&app, request).await, result);
        let replay = callback_request(&format!("code=valid-code&state={state}"), &cookie, &owner);
        assert_callback_failure(common::send(&app, replay).await, "expired");
    }

    let (cookie, state) = begin_callback(&app).await;
    clock.advance(ats_core::auth::sso::FLOW_LIFETIME);
    let expired = callback_request(&format!("code=valid-code&state={state}"), &cookie, &owner);
    assert_callback_failure(common::send(&app, expired).await, "expired");
    clock.set(common::start_time());

    let (cookie, state) = begin_callback(&app).await;
    let wrong_state = callback_request("code=valid-code&state=other-flow", &cookie, &owner);
    assert_callback_failure(common::send(&app, wrong_state).await, "expired");
    assert_eq!(
        common::call(&app, "DELETE", PATH, &owner, None)
            .await
            .status,
        204
    );
    let deleted_config =
        callback_request(&format!("code=valid-code&state={state}"), &cookie, &owner);
    assert_callback_failure(common::send(&app, deleted_config).await, "failed");
    assert_eq!(testing::snapshot(&pool, "sessions").await, sessions_before);
    let output = logs().contents();
    let organization_id = principal.organization_id().to_string();
    let organization_events: Vec<_> = output
        .lines()
        .filter(|line| line.contains(&organization_id))
        .collect();
    for event in [
        "sso.configuration.saved",
        "sso.configuration.deleted",
        "sso.sign_in.failed",
        "token_exchange_failed",
        "id_token_invalid",
        "nonce_mismatch",
        "email_unverified",
        "domain_not_allowed",
        "no_active_user",
    ] {
        assert!(
            organization_events.iter().any(|line| line.contains(event)),
            "{event} was not logged for the organization"
        );
    }
    for secret in [
        "owner@example.com",
        "synthetic-oidc-secret",
        "invalid-code",
        "deactivated@example.com",
        &owner,
        &state,
        &cookie,
    ] {
        assert!(
            !output.contains(secret),
            "a sensitive value appeared in the logs"
        );
    }
    pool.close().await;
}

#[tokio::test]
async fn invalid_configuration_reports_its_field_without_storing_a_row() {
    let (_db, pool, owner, _) = setup().await;
    let state = state(pool.clone());
    let mut extensions = state.extensions.clone();
    extensions.edition = ats_core::extensions::Edition::Enterprise;
    extensions.sso_provider = Some(Arc::new(TestProvider));
    let state = state.with_extensions(extensions);
    let app = router(
        state.clone().with_secrets(common::test_secret_keys()),
        LayerConfig::default(),
    );
    let valid = json!({
        "issuer": "https://identity.example.com/",
        "client_id": "client",
        "client_secret": "synthetic-oidc-secret",
        "allowed_email_domains": ["example.com"],
        "enabled": true,
    });
    let many_domains: Vec<_> = (0..21).map(|n| format!("example-{n}.com")).collect();
    let cases = [
        (
            "issuer",
            json!("http://identity.example.com/"),
            "/issuer",
            "issuer.invalid_url",
        ),
        (
            "issuer",
            json!("https://identity.example.com/?query"),
            "/issuer",
            "issuer.invalid_url",
        ),
        (
            "issuer",
            json!("https://identity.example.com/#fragment"),
            "/issuer",
            "issuer.invalid_url",
        ),
        (
            "issuer",
            json!("https://user@identity.example.com/"),
            "/issuer",
            "issuer.invalid_url",
        ),
        (
            "issuer",
            json!("https://private.example.com/"),
            "/issuer",
            "issuer.private_address",
        ),
        (
            "issuer",
            json!("https://unreachable.example.com/"),
            "/issuer",
            "issuer.unreachable",
        ),
        (
            "issuer",
            json!("https://invalid.example.com/"),
            "/issuer",
            "issuer.invalid_discovery",
        ),
        ("client_id", json!(""), "/client_id", "client_id.invalid"),
        (
            "client_secret",
            json!(""),
            "/client_secret",
            "client_secret.invalid",
        ),
        (
            "client_secret",
            json!(null),
            "/client_secret",
            "client_secret.required",
        ),
        (
            "allowed_email_domains",
            json!([]),
            "/allowed_email_domains",
            "allowed_email_domains.required",
        ),
        (
            "allowed_email_domains",
            json!(many_domains),
            "/allowed_email_domains",
            "allowed_email_domains.too_many",
        ),
        (
            "allowed_email_domains",
            json!(["example.com", "*.example.org"]),
            "/allowed_email_domains/1",
            "allowed_email_domains.invalid",
        ),
    ];
    for (field, value, pointer, code) in cases {
        let mut input = valid.clone();
        input[field] = value;
        let response = common::call(&app, "PUT", PATH, &owner, Some(input)).await;
        assert_eq!(response.status, 422, "{code}: {}", response.text);
        let body = response.json();
        assert_eq!(body["errors"][0]["pointer"], pointer);
        assert_eq!(body["errors"][0]["code"], code);
        assert!(!response.text.contains("synthetic-oidc-secret"));
        assert!(
            testing::snapshot(&pool, "sso_oidc_configurations")
                .await
                .is_empty()
        );
    }

    let no_keys = router(state, LayerConfig::default());
    let response = common::call(&no_keys, "PUT", PATH, &owner, Some(valid)).await;
    assert_eq!(response.status, 503);
    assert_eq!(
        response.json()["type"],
        "urn:talvoro:problem:encryption-not-configured"
    );
    assert!(
        testing::snapshot(&pool, "sso_oidc_configurations")
            .await
            .is_empty()
    );
    pool.close().await;
}

/// An identity provider for two tenants: a code is good only at the issuer that issued it.
#[derive(Debug)]
struct TwoTenantProvider;

impl SsoProvider for TwoTenantProvider {
    fn available(
        &self,
        _organization: ats_core::ids::OrganizationId,
        _now: jiff::Timestamp,
    ) -> bool {
        true
    }
    fn discover<'a>(
        &'a self,
        _issuer: &'a str,
        _mode: DiscoveryMode,
        _now: jiff::Timestamp,
    ) -> BoxFuture<'a, Result<AuthorizationEndpoint, DiscoveryError>> {
        Box::pin(async { Ok("https://identity.example.com/authorize".parse().unwrap()) })
    }

    fn exchange<'a>(
        &'a self,
        request: CodeExchange<'a>,
    ) -> BoxFuture<'a, Result<VerifiedIdentity, ExchangeError>> {
        Box::pin(async move {
            // The ID token carries the issuer that signed it; the flow's own issuer must match.
            let signed_by = request.code.strip_prefix("issued-by-").unwrap_or_default();
            if request.issuer != format!("https://{signed_by}.example.com/") {
                return Err(ExchangeError::IdTokenInvalid);
            }
            Ok(VerifiedIdentity {
                email: Some("owner@example.com".to_owned()),
                email_verified: Some(true),
            })
        })
    }
}

/// A flow of organization A always meets A's configured identity provider: a code issued by the
/// provider configured for B fails as a wrong issuer, and A's own code still signs in.
#[tokio::test]
async fn a_flow_of_one_organization_never_meets_the_identity_provider_of_another() {
    let (_db, pool, owner_a, _) = setup().await;
    let (org_b, _) = testing::create_organization(&pool, "sso-other").await;
    let user_b =
        testing::insert_user(&pool, org_b, "owner@example.com", OrgRole::Owner, None).await;
    let owner_b = common::session_for(&pool, org_b, user_b).await;

    let state = state(pool.clone());
    let mut extensions = state.extensions.clone();
    extensions.edition = ats_core::extensions::Edition::Enterprise;
    extensions.sso_provider = Some(Arc::new(TwoTenantProvider));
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
    for (owner, name) in [(&owner_a, "a"), (&owner_b, "b")] {
        let saved = common::call(
            &app,
            "PUT",
            PATH,
            owner,
            Some(json!({
                "issuer": format!("https://{name}.example.com/"),
                "client_id": "client",
                "client_secret": "synthetic-oidc-secret",
                "allowed_email_domains": ["example.com"],
                "enabled": true,
            })),
        )
        .await;
        assert_eq!(saved.status, 200, "{}", saved.text);
    }

    let begin = |slug: &'static str| {
        let app = app.clone();
        async move {
            let start = common::send(
                &app,
                common::session_request(
                    "POST",
                    "/v1/auth/sso/start",
                    None,
                    Some(&json!({
                        "organization_slug": slug,
                        "email": "owner@example.com",
                        "redirect": "/jobs",
                    })),
                ),
            )
            .await;
            assert_eq!(start.status, 200, "{}", start.text);
            let url: AuthorizationEndpoint = start.json()["authorization_url"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap();
            let state = url
                .query_pairs()
                .find(|(name, _)| name == "state")
                .unwrap()
                .1
                .into_owned();
            (
                start.set_cookie().split(';').next().unwrap().to_owned(),
                state,
            )
        }
    };
    let sessions_before = testing::snapshot(&pool, "sessions").await;

    let (cookie, state) = begin("sso-config").await;
    let foreign = callback_request(&format!("code=issued-by-b&state={state}"), &cookie, "none");
    assert_callback_failure(common::send(&app, foreign).await, "failed");
    assert_eq!(testing::snapshot(&pool, "sessions").await, sessions_before);

    let (cookie, state) = begin("sso-config").await;
    let own = callback_request(&format!("code=issued-by-a&state={state}"), &cookie, "none");
    let signed_in = common::send(&app, own).await;
    assert_eq!(signed_in.status, 303, "{}", signed_in.text);
    assert_eq!(signed_in.headers["location"], "/jobs");
    pool.close().await;
}

/// A start that succeeds is released from the per-IP window: far more than `IP_LIMIT` of them
/// from one address in one window are all answered, and none is rate limited.
#[tokio::test]
async fn successful_starts_do_not_count_toward_the_per_ip_limit() {
    let (_db, pool, owner, _) = setup().await;
    let (app, _clock) = configured_callback_app(&pool, &owner).await;
    for attempt in 0..(ats_core::auth::throttle::IP_LIMIT + 5) {
        let start = common::send(
            &app,
            common::session_request(
                "POST",
                "/v1/auth/sso/start",
                None,
                Some(&json!({
                    "organization_slug": "sso-config",
                    "email": "owner@example.com",
                    "redirect": "/jobs",
                })),
            ),
        )
        .await;
        assert_eq!(start.status, 200, "start {attempt}: {}", start.text);
    }
    pool.close().await;
}

fn enterprise_app(pool: sqlx::PgPool) -> axum::Router {
    enterprise_app_at(pool, Arc::new(ManualClock::new(common::start_time())))
}

fn enterprise_app_at(pool: sqlx::PgPool, clock: Arc<ManualClock>) -> axum::Router {
    let state = state(pool).with_clock(clock);
    let mut extensions = state.extensions.clone();
    extensions.edition = ats_core::extensions::Edition::Enterprise;
    extensions.sso_provider = Some(Arc::new(TestProvider));
    router(
        state
            .with_extensions(extensions)
            .with_secrets(common::test_secret_keys()),
        LayerConfig::default(),
    )
}

fn configuration(secret: Option<&str>, version: Option<&serde_json::Value>) -> serde_json::Value {
    let mut body = json!({
        "issuer": "https://identity.example.com/",
        "client_id": "client",
        "allowed_email_domains": ["example.com"],
        "enabled": true,
    });
    if let Some(secret) = secret {
        body["client_secret"] = secret.into();
    }
    if let Some(version) = version {
        body["expected_version"] = version.clone();
    }
    body
}

fn assert_stale(response: &common::TestResponse) {
    response.assert_problem(
        "urn:talvoro:problem:sso-configuration-changed",
        "SSO Configuration Changed",
        409,
        PATH,
    );
    assert!(
        response.json().get("version").is_none(),
        "{}",
        response.text
    );
}

#[tokio::test]
async fn a_save_of_a_configuration_the_owner_has_not_seen_is_refused() {
    let (_db, pool, owner, admin) = setup().await;
    let app = enterprise_app(pool.clone());
    let put = async |token: &str, body| common::call(&app, "PUT", PATH, token, Some(body)).await;
    let rows = async || testing::snapshot(&pool, "sso_oidc_configurations").await;
    let none = serde_json::Value::Null;

    let ghost = json!("0".repeat(64));
    assert_stale(&put(&owner, configuration(Some("first"), Some(&ghost))).await);
    assert!(rows().await.is_empty());

    let first = put(&owner, configuration(Some("first"), Some(&none))).await;
    assert_eq!(first.status, 200, "{}", first.text);
    let v1 = first.json()["version"].clone();
    assert_eq!(v1.as_str().unwrap().len(), 64);
    let read = common::call(&app, "GET", PATH, &owner, None).await;
    assert_eq!(read.json()["version"], v1);

    // A replaced secret alone moves the version.
    let second = put(&owner, configuration(Some("second"), Some(&v1))).await;
    assert_eq!(second.status, 200, "{}", second.text);
    let v2 = second.json()["version"].clone();
    assert_ne!(v1, v2);

    let before = rows().await;
    // Without a secret, another identity would need one: the old page still learns it is old.
    let mut moved = configuration(None, Some(&v1));
    moved["client_id"] = "other-client".into();
    assert_stale(&put(&owner, moved).await);
    // So would input that fails validation or discovery.
    for (field, value) in [
        ("issuer", json!("https://unreachable.example.com/")),
        ("allowed_email_domains", json!([])),
        ("enabled", json!(false)),
    ] {
        let mut body = configuration(None, Some(&v1));
        body[field] = value;
        assert_stale(&put(&owner, body).await);
    }
    assert_stale(&put(&owner, configuration(Some("second"), Some(&v1))).await);
    assert_stale(&put(&owner, configuration(Some("first"), Some(&none))).await);
    let forbidden = put(&admin, configuration(None, Some(&v1))).await;
    assert_eq!(forbidden.status, 403, "{}", forbidden.text);
    assert_eq!(rows().await, before);

    // A resend after a lost answer, compared after normalization.
    let mut resend = configuration(None, Some(&v1));
    resend["allowed_email_domains"] = json!(["EXAMPLE.COM."]);
    let resent = put(&owner, resend).await;
    assert_eq!(resent.status, 200, "{}", resent.text);
    assert_eq!(resent.json()["version"], v2);
    assert_eq!(rows().await, before);

    for bad in [json!(""), json!("A".repeat(64))] {
        let response = put(&owner, configuration(None, Some(&bad))).await;
        assert_eq!(response.status, 422, "{bad}: {}", response.text);
        assert_eq!(response.json()["errors"][0]["pointer"], "/expected_version");
        assert_eq!(
            response.json()["errors"][0]["code"],
            "expected_version.invalid"
        );
    }
    assert_eq!(rows().await, before);

    let blind = put(&owner, configuration(None, None)).await;
    assert_eq!(blind.status, 200, "{}", blind.text);
    let seen = blind.json()["version"].clone();
    let removed = common::call(&app, "DELETE", PATH, &owner, None).await;
    assert_eq!(removed.status, 204);
    assert_stale(&put(&owner, configuration(Some("third"), Some(&seen))).await);
    assert!(rows().await.is_empty());

    // The saves and refusals above are logged, and no line names a version of the configuration.
    let output = logs().contents();
    assert!(output.contains("sso.configuration.saved"), "{output}");
    for version in [&v1, &v2, &seen] {
        let version = version.as_str().unwrap();
        assert!(!output.contains(version), "a version appeared in the logs");
    }
    pool.close().await;
}

/// A transaction that holds every organization's lock, and its backend.
async fn hold_organizations(
    pool: &sqlx::PgPool,
) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM organizations FOR NO KEY UPDATE")
        .execute(&mut *tx)
        .await
        .unwrap();
    (tx, pid)
}

/// Both requests reach the organization lock before either can compare.
#[tokio::test]
async fn of_two_sso_saves_with_the_same_version_one_is_refused() {
    let (_db, pool, owner, _) = setup().await;
    let app = enterprise_app(pool.clone());
    let first = common::call(
        &app,
        "PUT",
        PATH,
        &owner,
        Some(configuration(Some("first"), None)),
    )
    .await;
    let version = first.json()["version"].clone();
    let (hold, pid) = hold_organizations(&pool).await;
    let save = |secret: &'static str| {
        let (app, owner) = (app.clone(), owner.clone());
        let body = configuration(Some(secret), Some(&version));
        tokio::spawn(async move { common::call(&app, "PUT", PATH, &owner, Some(body)).await })
    };
    let (one, two) = (save("one"), save("two"));
    testing::until_waiters_on(&pool, pid, 2).await;
    hold.commit().await.unwrap();

    let mut statuses = [one.await.unwrap().status, two.await.unwrap().status];
    statuses.sort_unstable();
    assert_eq!(statuses.map(|status| status.as_u16()), [200, 409]);
    pool.close().await;
}

/// Both refusals come after the credential check, so the session's activity is recorded
/// (spec §7.1 step 4): the one before discovery, and the one under the organization lock.
#[tokio::test]
async fn a_refused_sso_save_still_records_the_sessions_activity() {
    let (_db, pool, owner, _) = setup().await;
    let clock = Arc::new(ManualClock::new(common::start_time()));
    let app = enterprise_app_at(pool.clone(), clock.clone());
    let save = |secret: &str, version: Option<&serde_json::Value>| {
        let (app, owner) = (app.clone(), owner.clone());
        let body = configuration(Some(secret), version);
        tokio::spawn(async move { common::call(&app, "PUT", PATH, &owner, Some(body)).await })
    };
    let version = save("first", None).await.unwrap().json()["version"].clone();

    // Far enough apart for each extension to be due.
    clock.set(common::start_time() + Duration::from_secs(600));
    let sessions = testing::snapshot(&pool, "sessions").await;
    assert_stale(&save("second", Some(&json!("0".repeat(64)))).await.unwrap());
    assert_ne!(testing::snapshot(&pool, "sessions").await, sessions);

    clock.set(common::start_time() + Duration::from_secs(1200));
    let sessions = testing::snapshot(&pool, "sessions").await;
    let (mut hold, pid) = hold_organizations(&pool).await;
    let refused = save("second", Some(&version));
    // The request has passed the first comparison and waits for the lock.
    testing::until_waiters_on(&pool, pid, 1).await;
    sqlx::query("UPDATE sso_oidc_configurations SET enabled = false")
        .execute(&mut *hold)
        .await
        .unwrap();
    hold.commit().await.unwrap();
    assert_stale(&refused.await.unwrap());
    assert_ne!(testing::snapshot(&pool, "sessions").await, sessions);
    pool.close().await;
}

/// Spec §7.1 step 4: a refusal that comes after the credential was accepted is activity.
#[tokio::test]
async fn every_refusal_of_an_accepted_session_records_its_activity_once() {
    let (_db, pool, owner, admin) = setup().await;
    let clock = Arc::new(ManualClock::new(common::start_time()));
    let app = enterprise_app_at(pool.clone(), clock.clone());
    let valid = configuration(Some("synthetic-oidc-secret"), None);
    let with = |field: &str, value: serde_json::Value| {
        let mut body = valid.clone();
        body[field] = value;
        body
    };
    let refusals = [
        // Nothing is stored: every `PUT` below is refused.
        ("GET", &owner, None, 404),
        ("GET", &admin, None, 403),
        ("PUT", &admin, Some(valid.clone()), 403),
        ("DELETE", &admin, None, 403),
        ("PUT", &owner, Some(with("unknown", json!(1))), 422),
        (
            "PUT",
            &owner,
            Some(with("allowed_email_domains", json!([]))),
            422,
        ),
        (
            "PUT",
            &owner,
            Some(with("issuer", json!("https://unreachable.example.com/"))),
            422,
        ),
        (
            "PUT",
            &owner,
            Some(with("expected_version", json!("short"))),
            422,
        ),
    ];

    let mut at = common::start_time();
    for (method, session, body, status) in refusals {
        // Far enough apart for each extension to be due.
        at += Duration::from_secs(600);
        clock.set(at);
        let before = testing::snapshot(&pool, "sessions").await;
        let response = common::call(&app, method, PATH, session, body).await;
        assert_eq!(response.status, status, "{method}: {}", response.text);
        let after = testing::snapshot(&pool, "sessions").await;
        let changed = before.iter().filter(|row| !after.contains(row)).count();
        assert_eq!(changed, 1, "{method} {status}");
    }
    for (content_type, body, status) in [
        ("application/json", "{".to_owned(), 400),
        ("application/json", " ".repeat(8 << 20), 413),
        ("text/plain", "{}".to_owned(), 415),
    ] {
        at += Duration::from_secs(600);
        clock.set(at);
        let before = testing::snapshot(&pool, "sessions").await;
        let mut request = common::session_request("PUT", PATH, Some(&owner), None);
        request
            .headers_mut()
            .insert("content-type", content_type.parse().unwrap());
        *request.body_mut() = axum::body::Body::from(body);
        let response = common::send(&app, request).await;
        assert_eq!(response.status, status, "{}", response.text);
        let after = testing::snapshot(&pool, "sessions").await;
        let changed = before.iter().filter(|row| !after.contains(row)).count();
        assert_eq!(changed, 1, "PUT {status}");
    }
    pool.close().await;
}

/// The owner is demoted or deactivated while the removal waits for the lock: the `403`
/// records the activity, the `401` records nothing.
#[tokio::test]
async fn a_refusal_under_the_lock_records_activity_only_for_an_active_user() {
    for (change, status) in [
        ("UPDATE users SET org_role = 'admin'", 403),
        ("UPDATE users SET status = 'deactivated'", 401),
    ] {
        let (_db, pool, owner, _) = setup().await;
        let clock = Arc::new(ManualClock::new(common::start_time()));
        let app = enterprise_app_at(pool.clone(), clock.clone());
        clock.set(common::start_time() + Duration::from_secs(600));
        let before = testing::snapshot(&pool, "sessions").await;

        let (mut hold, pid) = hold_organizations(&pool).await;
        let refused = tokio::spawn({
            let (app, owner) = (app.clone(), owner.clone());
            async move { common::call(&app, "DELETE", PATH, &owner, None).await }
        });
        testing::until_waiters_on(&pool, pid, 1).await;
        sqlx::query(change).execute(&mut *hold).await.unwrap();
        hold.commit().await.unwrap();
        let response = refused.await.unwrap();

        assert_eq!(response.status, status, "{}", response.text);
        let after = testing::snapshot(&pool, "sessions").await;
        assert_eq!(after != before, status == 403, "{status}");
        pool.close().await;
    }
}
