//! The connect flow against the mock providers (interview scheduling spec §7.3).

mod common;

use std::sync::Arc;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_calendar_mock::CalendarMock;
use ats_core::auth::SessionSettings;
use ats_core::scheduling::calendar::OAuthClient;
use ats_core::scheduling::calendar::adapters::google;
use ats_core::secrets::SecretKeys;
use axum::Router;
use axum::http::StatusCode;
use common::{AuthApp, ORIGIN, call, session_for, test_secret_keys};
use serde_json::json;

const AUTHORIZE: &str = "/v1/me/calendar-connection/authorize";

/// A router with a Google client that talks to `mock`.
fn router(app: &AuthApp, mock: &CalendarMock, secrets: Option<Arc<SecretKeys>>) -> Router {
    let settings = google::settings(|name| match name {
        "GOOGLE_OAUTH_BASE_URL" => Some(mock.url().to_owned()),
        "GOOGLE_OAUTH_CLIENT_ID" => Some("client".to_owned()),
        "GOOGLE_OAUTH_CLIENT_SECRET" => Some("secret".to_owned()),
        _ => None,
    })
    .expect("settings")
    .expect("configured");
    let client = OAuthClient::new(settings, app.clock.clone()).expect("client");
    let mut state = AppState::new(app.pool.clone(), ats_core::testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            sessions: SessionSettings::default(),
            trusted_proxies: Vec::new(),
        })
        .with_calendar_provider(Arc::new(client));
    state.secrets = secrets;
    ats_api::app::router(state, LayerConfig::default())
}

async fn owner(app: &AuthApp) -> String {
    let org = app
        .bootstrap("acme", "owner@acme.test", "correct horse battery staple")
        .await;
    session_for(&app.pool, org.organization_id, org.owner_id).await
}

async fn stored_requests(app: &AuthApp) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut tx = app.pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    sqlx::query_as("SELECT lookup_key, code_verifier FROM calendar_oauth_requests")
        .fetch_all(&mut *tx)
        .await
        .expect("requests")
}

#[tokio::test]
async fn authorize_sets_the_cookie_and_stores_one_request_without_a_secret_in_the_clear() {
    let app = AuthApp::new().await;
    let mock = CalendarMock::start().await.expect("mock");
    let router = router(&app, &mock, Some(test_secret_keys()));
    let token = owner(&app).await;

    let response = call(
        &router,
        "POST",
        AUTHORIZE,
        &token,
        Some(json!({"provider": "google"})),
    )
    .await;

    assert_eq!(response.status, StatusCode::OK, "{}", response.text);
    let cookie = response.set_cookie();
    let (pair, attributes) = cookie.split_once("; ").expect("attributes");
    assert_eq!(
        attributes,
        "HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=600"
    );
    let value = pair
        .strip_prefix("__Host-veytor_calendar_oauth=")
        .expect("the calendar cookie");

    let url = response.json()["authorization_url"]
        .as_str()
        .expect("url")
        .to_owned();
    let url = reqwest::Url::parse(&url).expect("url");
    let parameter = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
            .unwrap_or_else(|| panic!("no {name}"))
    };
    assert_eq!(
        parameter("redirect_uri"),
        format!("{ORIGIN}/v1/calendar/oauth/callback")
    );
    assert_eq!(parameter("code_challenge_method"), "S256");
    assert_ne!(parameter("state"), parameter("nonce"));
    assert_ne!(parameter("state"), value);

    let requests = stored_requests(&app).await;
    assert_eq!(requests.len(), 1);
    let (lookup_key, verifier) = &requests[0];
    assert!(
        !lookup_key
            .windows(value.len())
            .any(|w| w == value.as_bytes())
    );
    assert_eq!(verifier.first(), Some(&1), "the encrypted layout");
}

#[tokio::test]
async fn authorize_stores_nothing_without_keys_or_a_client() {
    let app = AuthApp::new().await;
    let mock = CalendarMock::start().await.expect("mock");
    let token = owner(&app).await;

    let without_keys = router(&app, &mock, None);
    let response = call(
        &without_keys,
        "POST",
        AUTHORIZE,
        &token,
        Some(json!({"provider": "google"})),
    )
    .await;
    assert_eq!(
        response.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        response.text
    );
    assert!(response.text.contains("encryption-not-configured"));

    let with_keys = router(&app, &mock, Some(test_secret_keys()));
    let response = call(
        &with_keys,
        "POST",
        AUTHORIZE,
        &token,
        Some(json!({"provider": "microsoft"})),
    )
    .await;
    assert_eq!(
        response.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        response.text
    );
    assert!(response.text.contains("provider.not_configured"));

    assert!(stored_requests(&app).await.is_empty());
}
