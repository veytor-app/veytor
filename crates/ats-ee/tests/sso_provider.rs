//! The Enterprise OIDC provider against a fake identity provider on the loopback interface
//! (spec §9.2.5, §11 S11a items 9 and 14).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ats_core::auth::sso::FlowCookie;
use ats_core::extensions::sso::{
    CodeExchange, DiscoveryError, DiscoveryMode, ExchangeError, SsoProvider,
};
use ats_ee::sso::{OidcProvider, SsoSettings};
use axum::Router;
use axum::extract::{Form, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use rsa::RsaPrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::sha2::Sha256;
use rsa::signature::{SignatureEncoding, Signer};
use rsa::traits::PublicKeyParts;
use serde_json::json;
use tokio::sync::{Notify, Semaphore};

const CLIENT_ID: &str = "test-client";
const CLIENT_SECRET: &str = "test-secret";

fn rejected(
    result: Result<ats_core::extensions::sso::VerifiedIdentity, ExchangeError>,
    expected: ExchangeError,
) {
    match result {
        Err(error) => assert_eq!(error, expected),
        Ok(_) => panic!("expected {expected:?}, but the exchange succeeded"),
    }
}

fn now() -> Timestamp {
    "2026-12-18T10:00:00Z".parse().unwrap()
}

fn private_provider() -> OidcProvider {
    OidcProvider::new(SsoSettings {
        allow_private_issuers: true,
    })
    .unwrap()
}

fn public_provider() -> OidcProvider {
    OidcProvider::new(SsoSettings::default()).unwrap()
}

fn base64(value: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(value)
}

/// The `application/x-www-form-urlencoded` decoding of `value`, as an RFC 6749 §2.3.1 client
/// applies to the Basic credentials.
fn form_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len()
                && bytes[index + 1].is_ascii_hexdigit()
                && bytes[index + 2].is_ascii_hexdigit() =>
            {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap();
                decoded.push(u8::from_str_radix(hex, 16).unwrap());
                index += 3;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).unwrap()
}

/// What the fake identity provider's token endpoint puts in the ID token.
#[derive(Clone)]
struct IdTokenOptions {
    alg: &'static str,
    kid: String,
    issuer: Option<String>,
    audiences: Vec<String>,
    azp: Option<String>,
    exp_offset: i64,
    iat_offset: i64,
    nonce: Option<String>,
    email: Option<String>,
    email_verified: Option<bool>,
    omit: bool,
}

impl Default for IdTokenOptions {
    fn default() -> Self {
        Self {
            alg: "RS256",
            kid: "test-key".to_owned(),
            issuer: None,
            audiences: vec![CLIENT_ID.to_owned()],
            azp: None,
            exp_offset: 300,
            iat_offset: 0,
            nonce: None,
            email: Some("user@example.com".to_owned()),
            email_verified: Some(true),
            omit: false,
        }
    }
}

/// How the fake identity provider answers.
#[derive(Clone)]
struct FakeOptions {
    discovery_issuer: Option<String>,
    response_types: Vec<String>,
    code_challenge_methods: Option<Vec<String>>,
    token_endpoint: bool,
    /// Replace the `jwks_uri` / `token_endpoint` the discovery document names.
    jwks_uri: Option<String>,
    token_endpoint_url: Option<String>,
    auth_methods: Option<Vec<String>>,
    discovery_redirect: bool,
    discovery_oversized: bool,
    id_token: IdTokenOptions,
    userinfo_email: Option<String>,
    userinfo_email_verified: Option<bool>,
    userinfo_sub: Option<String>,
    /// The key ID of the one key the key endpoint publishes.
    published_kid: String,
    jwks_fails: bool,
    /// The key endpoint answers only once this has a permit.
    jwks_gate: Option<Arc<Semaphore>>,
    /// The client credentials the token endpoint accepts.
    client_id: String,
    client_secret: String,
}

impl Default for FakeOptions {
    fn default() -> Self {
        Self {
            discovery_issuer: None,
            response_types: vec!["code".to_owned()],
            code_challenge_methods: Some(vec!["S256".to_owned()]),
            token_endpoint: true,
            jwks_uri: None,
            token_endpoint_url: None,
            auth_methods: Some(vec!["client_secret_basic".to_owned()]),
            discovery_redirect: false,
            discovery_oversized: false,
            id_token: IdTokenOptions::default(),
            userinfo_email: None,
            userinfo_email_verified: None,
            userinfo_sub: None,
            published_kid: "test-key".to_owned(),
            jwks_fails: false,
            jwks_gate: None,
            client_id: CLIENT_ID.to_owned(),
            client_secret: CLIENT_SECRET.to_owned(),
        }
    }
}

#[derive(Default)]
struct Counts {
    discovery: AtomicUsize,
    jwks: AtomicUsize,
    token: AtomicUsize,
    userinfo: AtomicUsize,
}

struct FakeState {
    base: String,
    now: i64,
    key: RsaPrivateKey,
    options: Mutex<FakeOptions>,
    expected_nonce: Mutex<Option<String>>,
    last_code_verifier: Mutex<Option<String>>,
    counts: Counts,
    /// Signalled by every request to the key endpoint.
    jwks_arrived: Notify,
}

struct FakeIdentityProvider {
    base: String,
    state: Arc<FakeState>,
}

impl FakeIdentityProvider {
    async fn start(now: Timestamp) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(FakeState {
            base: base.clone(),
            now: now.as_second(),
            key: RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap(),
            options: Mutex::new(FakeOptions::default()),
            expected_nonce: Mutex::new(None),
            last_code_verifier: Mutex::new(None),
            counts: Counts::default(),
            jwks_arrived: Notify::new(),
        });
        let router = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/token", post(token))
            .route("/userinfo", get(userinfo))
            .with_state(state.clone());
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { base, state }
    }

    fn modify(&self, change: impl FnOnce(&mut FakeOptions)) {
        change(&mut self.state.options.lock().unwrap());
    }

    fn expect_nonce(&self, nonce: String) {
        *self.state.expected_nonce.lock().unwrap() = Some(nonce);
    }

    fn code_verifier(&self) -> Option<String> {
        self.state.last_code_verifier.lock().unwrap().clone()
    }

    fn count(&self, which: &str) -> usize {
        let counts = &self.state.counts;
        match which {
            "discovery" => counts.discovery.load(Ordering::SeqCst),
            "jwks" => counts.jwks.load(Ordering::SeqCst),
            "token" => counts.token.load(Ordering::SeqCst),
            "userinfo" => counts.userinfo.load(Ordering::SeqCst),
            other => panic!("no counter {other}"),
        }
    }
}

async fn discovery(State(state): State<Arc<FakeState>>) -> Response {
    state.counts.discovery.fetch_add(1, Ordering::SeqCst);
    let options = state.options.lock().unwrap().clone();
    if options.discovery_redirect {
        return Redirect::temporary("/jwks").into_response();
    }
    if options.discovery_oversized {
        return "x".repeat(1024 * 1024 + 1).into_response();
    }
    let issuer = options
        .discovery_issuer
        .clone()
        .unwrap_or_else(|| state.base.clone());
    let mut document = json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{}/authorize", state.base),
        "userinfo_endpoint": format!("{}/userinfo", state.base),
        "jwks_uri": options.jwks_uri.clone().unwrap_or_else(|| format!("{}/jwks", state.base)),
        "response_types_supported": options.response_types,
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
    });
    if options.token_endpoint {
        document["token_endpoint"] = json!(
            options
                .token_endpoint_url
                .clone()
                .unwrap_or_else(|| format!("{}/token", state.base))
        );
    }
    if let Some(methods) = &options.code_challenge_methods {
        document["code_challenge_methods_supported"] = json!(methods);
    }
    if let Some(methods) = &options.auth_methods {
        document["token_endpoint_auth_methods_supported"] = json!(methods);
    }
    axum::Json(document).into_response()
}

async fn jwks(State(state): State<Arc<FakeState>>) -> Response {
    state.counts.jwks.fetch_add(1, Ordering::SeqCst);
    state.jwks_arrived.notify_one();
    let options = state.options.lock().unwrap().clone();
    if let Some(gate) = options.jwks_gate {
        gate.acquire().await.unwrap().forget();
    }
    if options.jwks_fails {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let key = &state.key;
    axum::Json(json!({
        "keys": [{
            "kty": "RSA",
            "use": "sig",
            "alg": "RS256",
            "kid": options.published_kid,
            "n": base64(&key.n().to_bytes_be()),
            "e": base64(&key.e().to_bytes_be()),
        }]
    }))
    .into_response()
}

async fn token(
    State(state): State<Arc<FakeState>>,
    headers: HeaderMap,
    Form(form): Form<std::collections::HashMap<String, String>>,
) -> Response {
    state.counts.token.fetch_add(1, Ordering::SeqCst);
    let options = state.options.lock().unwrap().clone();
    let field = |name: &str| form.get(name).cloned();
    if let Some(verifier) = field("code_verifier") {
        *state.last_code_verifier.lock().unwrap() = Some(verifier);
    }
    // RFC 6749 §2.3.1: the Basic credentials are form-encoded, so decode them the same way.
    let basic = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Basic "))
        .map(|value| {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(value)
                .unwrap();
            let decoded = String::from_utf8(decoded).unwrap();
            let (client_id, client_secret) =
                decoded.split_once(':').expect("client_id:client_secret");
            (form_decode(client_id), form_decode(client_secret))
        });
    let authorized = basic == Some((options.client_id.clone(), options.client_secret.clone()))
        || (field("client_id").as_deref() == Some(options.client_id.as_str())
            && field("client_secret").as_deref() == Some(options.client_secret.as_str()));
    if !authorized {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }

    let id_token = if options.id_token.omit {
        None
    } else {
        let nonce = options
            .id_token
            .nonce
            .clone()
            .or_else(|| state.expected_nonce.lock().unwrap().clone());
        let issuer = options
            .id_token
            .issuer
            .clone()
            .unwrap_or_else(|| state.base.clone());
        let mut claims = json!({
            "iss": issuer,
            "sub": "subject-1",
            "aud": options.id_token.audiences,
            "exp": state.now + options.id_token.exp_offset,
            "iat": state.now + options.id_token.iat_offset,
        });
        if let Some(azp) = &options.id_token.azp {
            claims["azp"] = json!(azp);
        }
        if let Some(nonce) = nonce {
            claims["nonce"] = json!(nonce);
        }
        if let Some(email) = &options.id_token.email {
            claims["email"] = json!(email);
        }
        if let Some(verified) = options.id_token.email_verified {
            claims["email_verified"] = json!(verified);
        }
        Some(sign(
            &state.key,
            &options.id_token.kid,
            options.id_token.alg,
            &claims,
        ))
    };
    let mut body = json!({ "access_token": "access-token", "token_type": "Bearer" });
    if let Some(id_token) = id_token {
        body["id_token"] = json!(id_token);
    }
    axum::Json(body).into_response()
}

async fn userinfo(State(state): State<Arc<FakeState>>) -> Response {
    state.counts.userinfo.fetch_add(1, Ordering::SeqCst);
    let options = state.options.lock().unwrap().clone();
    let mut body = json!({
        "sub": options.userinfo_sub.unwrap_or_else(|| "subject-1".to_owned()),
    });
    if let Some(email) = options.userinfo_email {
        body["email"] = json!(email);
    }
    if let Some(verified) = options.userinfo_email_verified {
        body["email_verified"] = json!(verified);
    }
    axum::Json(body).into_response()
}

/// Signs one JWT with the fake provider's RSA key, or without a real signature for the
/// algorithms the API must refuse.
fn sign(key: &RsaPrivateKey, kid: &str, alg: &str, claims: &serde_json::Value) -> String {
    let header = json!({ "alg": alg, "kid": kid, "typ": "JWT" });
    let header = base64(header.to_string().as_bytes());
    let payload = base64(claims.to_string().as_bytes());
    let signing_input = format!("{header}.{payload}");
    let signature = match alg {
        "RS256" => {
            let signing_key = SigningKey::<Sha256>::new(key.clone());
            base64(&signing_key.sign(signing_input.as_bytes()).to_vec())
        }
        _ => String::new(),
    };
    format!("{signing_input}.{signature}")
}

/// One browser flow's values, and the exchange request built from them.
struct TestFlow {
    cookie: FlowCookie,
    issuer: String,
}

impl TestFlow {
    fn new(fake: &FakeIdentityProvider) -> Self {
        let cookie = FlowCookie::generate();
        fake.expect_nonce(cookie.nonce());
        Self {
            cookie,
            issuer: fake.base.clone(),
        }
    }

    async fn exchange(
        &self,
        provider: &OidcProvider,
        now: Timestamp,
    ) -> Result<ats_core::extensions::sso::VerifiedIdentity, ExchangeError> {
        self.exchange_with(provider, now, CLIENT_ID, CLIENT_SECRET)
            .await
    }

    async fn exchange_with(
        &self,
        provider: &OidcProvider,
        now: Timestamp,
        client_id: &str,
        client_secret: &str,
    ) -> Result<ats_core::extensions::sso::VerifiedIdentity, ExchangeError> {
        provider
            .exchange(CodeExchange {
                issuer: &self.issuer,
                client_id,
                client_secret,
                redirect_uri: "https://ats.veytor.test/v1/auth/sso/callback",
                code: "test-code",
                flow_cookie: &self.cookie,
                now,
            })
            .await
    }
}

#[tokio::test]
async fn discovery_returns_the_authorization_endpoint_and_is_cached() {
    let fake = FakeIdentityProvider::start(now()).await;
    let provider = private_provider();
    let endpoint = provider
        .discover(&fake.base, DiscoveryMode::Cached, now())
        .await
        .unwrap();
    assert_eq!(endpoint.as_str(), format!("{}/authorize", fake.base));
    provider
        .discover(&fake.base, DiscoveryMode::Cached, now())
        .await
        .unwrap();
    assert_eq!(fake.count("discovery"), 1);

    provider
        .discover(&fake.base, DiscoveryMode::Refresh, now())
        .await
        .unwrap();
    assert_eq!(fake.count("discovery"), 2);
}

#[tokio::test]
async fn a_cached_document_expires_after_an_hour() {
    let fake = FakeIdentityProvider::start(now()).await;
    let provider = private_provider();
    provider
        .discover(&fake.base, DiscoveryMode::Cached, now())
        .await
        .unwrap();
    let later: Timestamp = "2026-12-18T11:00:00Z".parse().unwrap();
    provider
        .discover(&fake.base, DiscoveryMode::Cached, later)
        .await
        .unwrap();
    assert_eq!(fake.count("discovery"), 2);
}

#[tokio::test]
async fn an_issuer_mismatch_is_invalid_discovery() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.discovery_issuer = Some("https://other.example".to_owned()));
    assert_eq!(
        private_provider()
            .discover(&fake.base, DiscoveryMode::Refresh, now())
            .await,
        Err(DiscoveryError::InvalidDiscovery)
    );
}

#[tokio::test]
async fn a_missing_code_response_type_is_invalid_discovery() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.response_types = vec!["id_token".to_owned()]);
    assert_eq!(
        private_provider()
            .discover(&fake.base, DiscoveryMode::Refresh, now())
            .await,
        Err(DiscoveryError::InvalidDiscovery)
    );
}

#[tokio::test]
async fn missing_s256_or_token_endpoint_is_invalid_discovery() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.code_challenge_methods = Some(vec!["plain".to_owned()]));
    assert_eq!(
        private_provider()
            .discover(&fake.base, DiscoveryMode::Refresh, now())
            .await,
        Err(DiscoveryError::InvalidDiscovery)
    );

    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.token_endpoint = false);
    assert_eq!(
        private_provider()
            .discover(&fake.base, DiscoveryMode::Refresh, now())
            .await,
        Err(DiscoveryError::InvalidDiscovery)
    );
}

/// Even with private issuers enabled, discovery rejects disallowed endpoint schemes.
#[tokio::test]
async fn discovery_rejects_disallowed_jwks_and_token_endpoint_schemes() {
    for refused in [
        "http://169.254.169.254/x",
        "http://10.0.0.5/x",
        "ftp://example.com/x",
    ] {
        let fake = FakeIdentityProvider::start(now()).await;
        fake.modify(|options| options.jwks_uri = Some(refused.to_owned()));
        assert_eq!(
            private_provider()
                .discover(&fake.base, DiscoveryMode::Refresh, now())
                .await,
            Err(DiscoveryError::InvalidDiscovery),
            "jwks_uri {refused}"
        );
        let fake = FakeIdentityProvider::start(now()).await;
        fake.modify(|options| options.token_endpoint_url = Some(refused.to_owned()));
        assert_eq!(
            private_provider()
                .discover(&fake.base, DiscoveryMode::Refresh, now())
                .await,
            Err(DiscoveryError::InvalidDiscovery),
            "token_endpoint {refused}"
        );
        assert_eq!(fake.count("jwks"), 0);
        assert_eq!(fake.count("token"), 0);
    }
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.discovery_redirect = true);
    assert_eq!(
        private_provider()
            .discover(&fake.base, DiscoveryMode::Refresh, now())
            .await,
        Err(DiscoveryError::Unreachable)
    );
    assert_eq!(fake.count("jwks"), 0);
}

#[tokio::test]
async fn an_oversized_document_is_unreachable() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.discovery_oversized = true);
    assert_eq!(
        private_provider()
            .discover(&fake.base, DiscoveryMode::Refresh, now())
            .await,
        Err(DiscoveryError::Unreachable)
    );
}

#[tokio::test]
async fn a_private_issuer_is_refused_without_the_setting() {
    for issuer in [
        "https://127.0.0.1:8443",
        "https://10.1.2.3",
        "https://172.16.0.1",
        "https://192.168.1.1",
        "https://169.254.169.254",
        "https://100.64.0.1",
        "https://0.0.0.0",
        "https://224.0.0.1",
        "https://255.255.255.255",
        "https://[::1]",
        "https://[fd00::1]",
        "https://[fe80::1]",
        "https://[::ffff:127.0.0.1]",
        "https://localhost:8443",
    ] {
        assert_eq!(
            public_provider()
                .discover(issuer, DiscoveryMode::Cached, now())
                .await,
            Err(DiscoveryError::PrivateAddress),
            "{issuer}"
        );
    }
}

#[tokio::test]
async fn a_loopback_http_issuer_works_only_with_the_setting() {
    let fake = FakeIdentityProvider::start(now()).await;
    assert!(
        private_provider()
            .discover(&fake.base, DiscoveryMode::Cached, now())
            .await
            .is_ok()
    );
    assert!(
        public_provider()
            .discover(&fake.base, DiscoveryMode::Cached, now())
            .await
            .is_err()
    );
}

// The guard is held across the awaits on purpose: it serializes the process-wide environment.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn a_proxy_from_the_environment_is_not_used() {
    static ENVIRONMENT: Mutex<()> = Mutex::new(());
    let _guard = ENVIRONMENT.lock().unwrap();
    // SAFETY: the tests that change the environment serialize on ENVIRONMENT.
    unsafe { std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:1") };
    let fake = FakeIdentityProvider::start(now()).await;
    let result = private_provider()
        .discover(&fake.base, DiscoveryMode::Cached, now())
        .await;
    unsafe { std::env::remove_var("HTTPS_PROXY") };
    assert!(result.is_ok());
}

#[tokio::test]
async fn exchange_signs_in_a_verified_identity() {
    let fake = FakeIdentityProvider::start(now()).await;
    let flow = TestFlow::new(&fake);
    let identity = flow.exchange(&private_provider(), now()).await.unwrap();
    assert_eq!(identity.email.as_deref(), Some("user@example.com"));
    assert_eq!(identity.email_verified, Some(true));
    assert_eq!(
        fake.code_verifier().as_deref(),
        Some(flow.cookie.pkce_verifier().as_str())
    );
    assert_eq!(fake.count("token"), 1);
    assert_eq!(fake.count("jwks"), 1);
}

#[tokio::test]
async fn client_secret_basic_form_encodes_the_client_id_and_secret() {
    // RFC 6749 §2.3.1: the client ID and secret are `application/x-www-form-urlencoded` before
    // Basic authentication. A secret with `+`, `=`, `&`, `%` and a space must arrive intact.
    let fake = FakeIdentityProvider::start(now()).await;
    let flow = TestFlow::new(&fake);
    let client_id = "client id";
    let client_secret = "s3cr3t+/= &%";
    fake.modify(|options| {
        options.client_id = client_id.to_owned();
        options.client_secret = client_secret.to_owned();
        options.id_token.audiences = vec![client_id.to_owned()];
    });
    let identity = flow
        .exchange_with(&private_provider(), now(), client_id, client_secret)
        .await
        .unwrap();
    assert_eq!(identity.email.as_deref(), Some("user@example.com"));
}

#[tokio::test]
async fn a_bad_signature_is_invalid() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.id_token.alg = "none");
    rejected(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await,
        ExchangeError::IdTokenInvalid,
    );

    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.id_token.alg = "HS256");
    rejected(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await,
        ExchangeError::IdTokenInvalid,
    );
}

#[tokio::test]
async fn a_wrong_issuer_is_invalid() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| {
        options.id_token.issuer = Some("https://other.example".to_owned());
    });
    rejected(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await,
        ExchangeError::IdTokenInvalid,
    );
}

#[tokio::test]
async fn audiences_must_name_the_client_and_a_second_audience_needs_azp() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.id_token.audiences = vec!["other-client".to_owned()]);
    rejected(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await,
        ExchangeError::IdTokenInvalid,
    );

    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| {
        options.id_token.audiences = vec![CLIENT_ID.to_owned(), "other-client".to_owned()];
    });
    rejected(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await,
        ExchangeError::IdTokenInvalid,
    );

    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| {
        options.id_token.audiences = vec![CLIENT_ID.to_owned(), "other-client".to_owned()];
        options.id_token.azp = Some(CLIENT_ID.to_owned());
    });
    assert!(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn the_expiry_and_issue_time_keep_a_minute_of_leeway() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.id_token.exp_offset = -30);
    assert!(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await
            .is_ok()
    );

    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.id_token.exp_offset = -120);
    rejected(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await,
        ExchangeError::IdTokenInvalid,
    );

    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.id_token.iat_offset = 30);
    assert!(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await
            .is_ok()
    );

    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.id_token.iat_offset = 120);
    rejected(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await,
        ExchangeError::IdTokenInvalid,
    );
}

#[tokio::test]
async fn a_wrong_nonce_is_nonce_mismatch() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.id_token.nonce = Some("another-nonce".to_owned()));
    rejected(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await,
        ExchangeError::NonceMismatch,
    );
}

#[tokio::test]
async fn a_missing_id_token_is_invalid() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.id_token.omit = true);
    rejected(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await,
        ExchangeError::IdTokenInvalid,
    );
}

#[tokio::test]
async fn an_email_only_in_userinfo_signs_in_and_its_subject_must_match() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| {
        options.id_token.email = None;
        options.id_token.email_verified = None;
        options.userinfo_email = Some("info@example.com".to_owned());
        options.userinfo_email_verified = Some(true);
    });
    let identity = TestFlow::new(&fake)
        .exchange(&private_provider(), now())
        .await
        .unwrap();
    assert_eq!(identity.email.as_deref(), Some("info@example.com"));
    assert_eq!(identity.email_verified, Some(true));
    assert_eq!(fake.count("userinfo"), 1);

    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| {
        options.id_token.email = None;
        options.userinfo_sub = Some("another-subject".to_owned());
        options.userinfo_email = Some("info@example.com".to_owned());
    });
    rejected(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await,
        ExchangeError::IdTokenInvalid,
    );
}

#[tokio::test]
async fn client_secret_post_is_used_when_discovery_lists_only_it() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| {
        options.auth_methods = Some(vec!["client_secret_post".to_owned()]);
    });
    assert!(
        TestFlow::new(&fake)
            .exchange(&private_provider(), now())
            .await
            .is_ok()
    );
}

/// The key set is cached for an hour per issuer, as the discovery document is.
#[tokio::test]
async fn the_key_set_is_cached_for_an_hour() {
    let fake = FakeIdentityProvider::start(now()).await;
    // Tokens that stay valid across the hour.
    fake.modify(|options| options.id_token.exp_offset = 7200);
    let provider = private_provider();
    assert!(
        TestFlow::new(&fake)
            .exchange(&provider, now())
            .await
            .is_ok()
    );
    assert_eq!(fake.count("jwks"), 1);

    let soon: Timestamp = "2026-12-18T10:30:00Z".parse().unwrap();
    assert!(TestFlow::new(&fake).exchange(&provider, soon).await.is_ok());
    assert_eq!(fake.count("jwks"), 1);

    let later: Timestamp = "2026-12-18T11:00:00Z".parse().unwrap();
    assert!(
        TestFlow::new(&fake)
            .exchange(&provider, later)
            .await
            .is_ok()
    );
    assert_eq!(fake.count("jwks"), 2);
}

#[tokio::test]
async fn an_unknown_key_id_refreshes_the_key_set_at_most_once_a_minute() {
    let fake = FakeIdentityProvider::start(now()).await;
    fake.modify(|options| options.id_token.kid = "unknown-key".to_owned());
    let provider = private_provider();
    rejected(
        TestFlow::new(&fake).exchange(&provider, now()).await,
        ExchangeError::IdTokenInvalid,
    );
    assert_eq!(fake.count("jwks"), 2);

    rejected(
        TestFlow::new(&fake).exchange(&provider, now()).await,
        ExchangeError::IdTokenInvalid,
    );
    assert_eq!(fake.count("jwks"), 2);
}

#[tokio::test]
async fn a_failing_key_endpoint_is_asked_at_most_once_a_minute() {
    let fake = FakeIdentityProvider::start(now()).await;
    let provider = private_provider();
    assert!(
        TestFlow::new(&fake)
            .exchange(&provider, now())
            .await
            .is_ok()
    );
    fake.modify(|options| {
        options.id_token.kid = "unknown-key".to_owned();
        options.jwks_fails = true;
    });

    for seconds in [0, 1, 59] {
        let at = now() + std::time::Duration::from_secs(seconds);
        rejected(
            TestFlow::new(&fake).exchange(&provider, at).await,
            ExchangeError::IdTokenInvalid,
        );
    }
    assert_eq!(fake.count("jwks"), 2);

    let next_minute = now() + std::time::Duration::from_secs(60);
    rejected(
        TestFlow::new(&fake).exchange(&provider, next_minute).await,
        ExchangeError::IdTokenInvalid,
    );
    assert_eq!(fake.count("jwks"), 3);
}

/// A provider with the old key set cached, whose identity provider has since rotated its key
/// and holds every further key request until the returned gate gets a permit.
async fn rotated_behind_a_gate() -> (FakeIdentityProvider, OidcProvider, Arc<Semaphore>) {
    let fake = FakeIdentityProvider::start(now()).await;
    let provider = private_provider();
    assert!(
        TestFlow::new(&fake)
            .exchange(&provider, now())
            .await
            .is_ok()
    );
    // Consumes the signal of that first key request.
    fake.state.jwks_arrived.notified().await;
    let gate = Arc::new(Semaphore::new(0));
    fake.modify(|options| {
        options.id_token.kid = "new-key".to_owned();
        options.published_kid = "new-key".to_owned();
        options.jwks_gate = Some(gate.clone());
    });
    (fake, provider, gate)
}

/// Sequential round trips to the fake provider, so that a sign-in started before them has had
/// the time to reach its own wait.
async fn round_trips(fake: &FakeIdentityProvider) {
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    for _ in 0..50 {
        http.get(format!("{}/.well-known/openid-configuration", fake.base))
            .send()
            .await
            .unwrap();
    }
}

/// The browser flow whose nonce the fake provider expects is the last one made, so two flows
/// at once must share one cookie.
#[tokio::test]
async fn a_sign_in_during_a_key_refresh_waits_for_its_result() {
    let (fake, provider, gate) = rotated_behind_a_gate().await;
    let flow = TestFlow::new(&fake);
    let first = flow.exchange(&provider, now());
    let second = async {
        fake.state.jwks_arrived.notified().await;
        flow.exchange(&provider, now()).await
    };
    let release = async {
        while fake.count("token") < 3 {
            tokio::task::yield_now().await;
        }
        round_trips(&fake).await;
        gate.add_permits(10);
    };

    let (first, second, ()) = tokio::join!(first, second, release);

    assert!(first.is_ok());
    assert!(second.is_ok());
    assert_eq!(fake.count("jwks"), 2);
}

#[tokio::test]
async fn an_abandoned_sign_in_does_not_abandon_the_key_refresh() {
    let (fake, provider, gate) = rotated_behind_a_gate().await;
    let flow = TestFlow::new(&fake);
    tokio::select! {
        _ = flow.exchange(&provider, now()) => panic!("the key request is still held"),
        () = fake.state.jwks_arrived.notified() => {}
    }
    gate.add_permits(10);

    assert!(flow.exchange(&provider, now()).await.is_ok());
    assert_eq!(fake.count("jwks"), 2);
}

#[test]
fn the_enterprise_sso_code_names_no_private_rsa_signing_key() {
    fn scan(directory: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                if source.contains("CoreRsaPrivateSigningKey") {
                    found.push(path.display().to_string());
                }
            }
        }
    }
    let mut found = Vec::new();
    scan(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    assert!(found.is_empty(), "{found:?}");
}
