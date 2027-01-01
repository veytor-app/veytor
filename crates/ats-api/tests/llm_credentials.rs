//! ATS-001 S9a: `GET`, `PUT`, and `DELETE /v1/llm-credentials` (spec §7.9).
//!
//! - AC 1: owners and admins manage the configuration; the key is stored encrypted and no
//!   response ever carries it.
//! - AC 5: without `SECRETS_ENCRYPTION_KEYS`, a `PUT` with an `api_key` answers
//!   `503 encryption-not-configured` and the table holds no row with the key in any form.
//! - S9c: a `PUT` that changes `provider` or `base_url` without an `api_key` answers
//!   `422 api_key.required` for a provider that needs a key and stores nothing, and removes the
//!   stored key for `ollama`; a model-only change keeps it.
//! - ADR 0003 §6: the API refuses to start when a stored key names an unconfigured key version.

mod common;

use std::sync::Arc;

use ats_api::app::{ApiConfig, AppState, AuthConfig, LayerConfig, PreparedApi, StartupError};
use ats_core::ai::ManualClock;
use ats_core::auth::{OrgRole, SessionSettings};
use ats_core::ids::{OrganizationId, UserId};
use ats_core::llm_credentials::MissingKeyVersion;
use ats_core::secrets::test_key_entry;
use ats_core::testing::{self, TestDatabase};
use axum::Router;
use serde_json::{Value, json};
use sqlx::PgPool;

use common::{AuthApp, ORIGIN, TestResponse, call, session_for};

const KEY: &str = "sk-live-PLANTED-3f9a7c";
const PATH: &str = "/v1/llm-credentials";

struct Org {
    id: OrganizationId,
    owner: UserId,
    admin: UserId,
    member: UserId,
}

async fn org(pool: &PgPool, slug: &str) -> Org {
    let (id, _) = testing::create_organization(pool, slug).await;
    let user = |role, name: &str| {
        let email = format!("{name}.{slug}@example.com");
        async move { testing::insert_user(pool, id, &email, role, None).await }
    };
    Org {
        id,
        owner: user(OrgRole::Owner, "owner").await,
        admin: user(OrgRole::Admin, "admin").await,
        member: user(OrgRole::Member, "member").await,
    }
}

fn full(provider: &str, key: Option<&str>) -> Value {
    let mut body = json!({
        "provider": provider,
        "base_url": "https://llm.example.com/v1/",
        "model": " gpt-x ",
        "embedding_model": "embed-x",
    });
    if let Some(key) = key {
        body["api_key"] = json!(key);
    }
    body
}

/// The stored rows, read in system scope, as JSON text (the key column in hex).
async fn rows(pool: &PgPool) -> String {
    testing::snapshot(pool, "llm_credentials").await.join("\n")
}

fn assert_no_key(response: &TestResponse) {
    assert!(!response.text.contains(KEY), "{}", response.text);
    assert!(!response.text.contains("api_key\""), "{}", response.text);
}

#[tokio::test]
async fn owners_and_admins_manage_the_configuration_and_never_see_the_key() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "llm-a").await;
    let other = org_with_config(&app).await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let admin = session_for(&app.pool, org.id, org.admin).await;
    let member = session_for(&app.pool, org.id, org.member).await;

    let none = call(&app.router, "GET", PATH, &owner, None).await;
    none.assert_problem("urn:talvoro:problem:not-found", "Not Found", 404, PATH);

    let saved = call(
        &app.router,
        "PUT",
        PATH,
        &owner,
        Some(full("openai-compatible", Some(KEY))),
    )
    .await;
    assert_eq!(saved.status, 200, "{}", saved.text);
    assert_no_key(&saved);
    let body = saved.json();
    assert_eq!(body["provider"], "openai-compatible");
    assert_eq!(body["base_url"], "https://llm.example.com/v1");
    assert_eq!(body["model"], "gpt-x");
    assert_eq!(body["embedding_model"], "embed-x");
    assert_eq!(body["api_key_set"], true);
    assert_eq!(body["updated_by"], org.owner.to_string());
    assert_eq!(body["updated_at"], common::start_time().to_string());

    let stored = rows(&app.pool).await;
    assert!(!stored.contains(KEY), "{stored}");
    assert!(!stored.contains(&hex(KEY)), "{stored}");

    // Admins read and save too; the key stays when it is left out and the endpoint is the same.
    let read = call(&app.router, "GET", PATH, &admin, None).await;
    assert_eq!(read.status, 200, "{}", read.text);
    assert_no_key(&read);
    assert_eq!(read.json(), body);
    let before = rows(&app.pool).await;
    let kept = call(
        &app.router,
        "PUT",
        PATH,
        &admin,
        Some(json!({
            "provider": "openai-compatible",
            "base_url": "https://llm.example.com/v1",
            "model": "gpt-y",
        })),
    )
    .await;
    assert_eq!(kept.status, 200, "{}", kept.text);
    assert_eq!(kept.json()["api_key_set"], true);
    assert_eq!(kept.json()["base_url"], "https://llm.example.com/v1");
    assert_eq!(kept.json()["model"], "gpt-y");
    assert_eq!(kept.json()["embedding_model"], Value::Null);
    assert_eq!(kept.json()["updated_by"], org.admin.to_string());
    let after = rows(&app.pool).await;
    assert_eq!(
        ciphertext(&before),
        ciphertext(&after),
        "the stored key changed"
    );

    // Members cannot even read it.
    for (method, body) in [
        ("GET", None),
        ("PUT", Some(full("ollama", None))),
        ("DELETE", None),
    ] {
        let response = call(&app.router, method, PATH, &member, body).await;
        response.assert_problem("urn:talvoro:problem:forbidden", "Forbidden", 403, PATH);
    }
    assert_eq!(rows(&app.pool).await, after);

    // Delete, then nothing; deleting again is still `204`.
    for _ in 0..2 {
        let deleted = call(&app.router, "DELETE", PATH, &owner, None).await;
        assert_eq!(deleted.status, 204, "{}", deleted.text);
    }
    assert_eq!(
        call(&app.router, "GET", PATH, &owner, None).await.status,
        404
    );
    // The other organization's configuration is untouched throughout.
    assert_eq!(rows(&app.pool).await, other);
}

/// Stores a configuration for a second organization and returns the table's rows.
async fn org_with_config(app: &AuthApp) -> String {
    let other = org(&app.pool, "llm-other").await;
    let token = session_for(&app.pool, other.id, other.owner).await;
    let response = call(
        &app.router,
        "PUT",
        PATH,
        &token,
        Some(full("anthropic", Some("sk-other-org"))),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    rows(&app.pool).await
}

fn hex(text: &str) -> String {
    text.bytes().map(|b| format!("{b:02x}")).collect()
}

fn ciphertext(rows: &str) -> Vec<String> {
    rows.lines()
        .map(|row| {
            let value: Value = serde_json::from_str(row).unwrap();
            value["api_key_ciphertext"].to_string()
        })
        .collect()
}

#[tokio::test]
async fn invalid_configurations_are_rejected_with_codes() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "llm-invalid").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let cases = [
        (json!({ "provider": "fake", "model": "m" }), None),
        (json!({ "provider": "openai", "model": "m" }), None),
        (json!({ "provider": "ollama" }), None),
        (
            json!({ "provider": "ollama", "model": "m", "api_key_hint": "x" }),
            None,
        ),
        (
            json!({ "provider": "ollama", "model": "m", "base_url": "ftp://host" }),
            Some("base_url.invalid"),
        ),
        (
            json!({ "provider": "ollama", "model": "   " }),
            Some("model.invalid_length"),
        ),
        (
            json!({ "provider": "ollama", "model": "m", "api_key": " " }),
            Some("api_key.invalid_length"),
        ),
        (
            json!({ "provider": "gemini", "model": "m" }),
            Some("api_key.required"),
        ),
    ];
    for (body, code) in cases {
        let response = call(&app.router, "PUT", PATH, &owner, Some(body.clone())).await;
        assert_eq!(response.status, 422, "{body}: {}", response.text);
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:validation-failed"
        );
        if let Some(code) = code {
            assert_eq!(response.json()["errors"][0]["code"], code, "{body}");
        }
    }
    assert_eq!(rows(&app.pool).await, "");
}

/// AC 5.
#[tokio::test]
async fn without_encryption_keys_a_key_is_refused_and_nothing_is_stored() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "llm-unkeyed").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let unkeyed = unkeyed_router(&app);

    let response = call(
        &unkeyed,
        "PUT",
        PATH,
        &owner,
        Some(full("anthropic", Some(KEY))),
    )
    .await;
    response.assert_problem(
        "urn:talvoro:problem:encryption-not-configured",
        "Encryption Not Configured",
        503,
        PATH,
    );
    assert_no_key(&response);
    let stored = rows(&app.pool).await;
    assert_eq!(stored, "", "a row was written");
    assert!(!stored.contains(KEY) && !stored.contains(&hex(KEY)));

    // A provider without a key needs no encryption.
    let local = call(&unkeyed, "PUT", PATH, &owner, Some(full("ollama", None))).await;
    assert_eq!(local.status, 200, "{}", local.text);
    assert_eq!(local.json()["api_key_set"], false);
    // And a key is still refused for it, leaving the stored row as it was.
    let before = rows(&app.pool).await;
    let refused = call(
        &unkeyed,
        "PUT",
        PATH,
        &owner,
        Some(full("ollama", Some(KEY))),
    )
    .await;
    assert_eq!(refused.status, 503, "{}", refused.text);
    let after = rows(&app.pool).await;
    assert_eq!(after, before);
    assert!(!after.contains(KEY) && !after.contains(&hex(KEY)));
}

/// The same database and clock as `app`, without `SECRETS_ENCRYPTION_KEYS`.
fn unkeyed_router(app: &AuthApp) -> Router {
    let state = AppState::new(app.pool.clone(), ats_core::testing::digest_keys())
        .with_clock(Arc::new(ManualClock::new(common::start_time())))
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            sessions: SessionSettings::default(),
            trusted_proxies: Vec::new(),
        });
    assert!(state.secrets.is_none());
    ats_api::app::router(state, LayerConfig::default())
}

fn config_for(test_db: &TestDatabase, keys: Option<String>) -> ApiConfig {
    let mut config = ApiConfig::from_lookup(|name| match name {
        "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
        "SPAM_NETWORK_KEY" => Some(testing::TEST_SPAM_NETWORK_KEY.to_owned()),
        "SCHEDULING_LINK_KEY" => Some(ats_core::testing::TEST_SCHEDULING_LINK_KEY.to_owned()),
        "TALENT_SEARCH_CURSOR_KEY" => {
            Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
        }
        "DATABASE_URL" => Some(test_db.url()),
        "SECRETS_ENCRYPTION_KEYS" => keys.clone(),
        _ => None,
    })
    .expect("config");
    config.database = test_db.settings();
    config
}

/// ADR 0003 §6: a stored key under a version that is not configured stops startup.
#[tokio::test]
async fn startup_refuses_a_stored_key_whose_version_is_not_configured() {
    let test_db = TestDatabase::create().await;
    let api = PreparedApi::prepare(&config_for(&test_db, None))
        .await
        .expect("no stored key: starts without keys");
    drop(api);

    let pool = ats_core::db::connect(&test_db.settings()).await.unwrap();
    let org = org(&pool, "llm-startup").await;
    let keys =
        ats_core::secrets::SecretKeys::parse(&ats_core::secret::Secret::new(test_key_entry(5, 9)))
            .unwrap();
    let mut tx = testing::tenant_tx(&pool, org.id).await;
    let valid = ats_core::llm_credentials::validate(ats_core::llm_credentials::CredentialsInput {
        provider: "anthropic".to_owned(),
        model: "m".to_owned(),
        api_key: Some(ats_core::secret::Secret::new(KEY.to_owned())),
        ..Default::default()
    })
    .unwrap();
    ats_core::llm_credentials::save(&mut tx, Some(&keys), valid, org.owner, common::start_time())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    pool.close().await;

    for keys in [None, Some(test_key_entry(6, 9))] {
        match PreparedApi::prepare(&config_for(&test_db, keys)).await {
            Err(err @ StartupError::SecretKeyMissing(MissingKeyVersion { version: 5 })) => {
                let text = err.to_string();
                assert!(text.contains("key version 5"), "{text}");
                assert!(!text.contains(KEY), "{text}");
            }
            other => panic!("{:?}", other.map(|_| ())),
        }
    }
    let rotated = format!("{},{}", test_key_entry(6, 1), test_key_entry(5, 9));
    PreparedApi::prepare(&config_for(&test_db, Some(rotated)))
        .await
        .expect("every stored version configured: starts");
}

#[test]
fn invalid_encryption_settings_fail_without_printing_them() {
    let lookup = |keys: &'static str, fallback: &'static str| {
        move |name: &str| match name {
            "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
            "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
            "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
            "SPAM_NETWORK_KEY" => Some(testing::TEST_SPAM_NETWORK_KEY.to_owned()),
            "SCHEDULING_LINK_KEY" => Some(ats_core::testing::TEST_SCHEDULING_LINK_KEY.to_owned()),
            "TALENT_SEARCH_CURSOR_KEY" => {
                Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
            }
            "DATABASE_URL" => Some("postgres://u:p@127.0.0.1:1/db".to_owned()),
            "SECRETS_ENCRYPTION_KEYS" => Some(keys.to_owned()),
            "LLM_CREDENTIALS_FALLBACK" => Some(fallback.to_owned()),
            _ => None,
        }
    };
    let err = ApiConfig::from_lookup(lookup("1:c2VjcmV0LXRvby1zaG9ydA==", "none")).unwrap_err();
    assert_eq!(
        err.to_string(),
        "SECRETS_ENCRYPTION_KEYS has an invalid value"
    );
    let good = Box::leak(test_key_entry(1, 3).into_boxed_str());
    let err = ApiConfig::from_lookup(lookup(good, "always")).unwrap_err();
    assert_eq!(
        err.to_string(),
        "LLM_CREDENTIALS_FALLBACK has an invalid value"
    );
    let config = ApiConfig::from_lookup(lookup(good, "env")).unwrap();
    assert_eq!(
        config.llm_credentials_fallback,
        ats_core::llm_credentials::CredentialsFallback::Env
    );
    assert_eq!(
        config.secrets.as_ref().map(|keys| keys.current_version()),
        Some(1)
    );
    assert!(!format!("{config:?}").contains(&good[2..]));
}

#[test]
fn private_endpoints_default_to_deny_and_reject_other_values() {
    let lookup = |value: Option<&'static str>| {
        move |name: &str| match name {
            "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
            "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
            "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
            "SPAM_NETWORK_KEY" => Some(testing::TEST_SPAM_NETWORK_KEY.to_owned()),
            "SCHEDULING_LINK_KEY" => Some(ats_core::testing::TEST_SCHEDULING_LINK_KEY.to_owned()),
            "TALENT_SEARCH_CURSOR_KEY" => {
                Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
            }
            "DATABASE_URL" => Some("postgres://u:p@127.0.0.1:1/db".to_owned()),
            "LLM_PRIVATE_ENDPOINTS" => value.map(str::to_owned),
            _ => None,
        }
    };
    use ats_core::llm_credentials::PrivateEndpoints;
    let config = ApiConfig::from_lookup(lookup(None)).unwrap();
    assert_eq!(config.llm_private_endpoints, PrivateEndpoints::Deny);
    let config = ApiConfig::from_lookup(lookup(Some("allow"))).unwrap();
    assert_eq!(config.llm_private_endpoints, PrivateEndpoints::Allow);
    let err = ApiConfig::from_lookup(lookup(Some("maybe"))).unwrap_err();
    assert_eq!(
        err.to_string(),
        "LLM_PRIVATE_ENDPOINTS has an invalid value"
    );
}

/// S9c: a stored key is only ever sent to the endpoint it was saved for.
#[tokio::test]
async fn changing_the_endpoint_requires_the_key_again() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "llm-endpoint").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let saved = call(
        &app.router,
        "PUT",
        PATH,
        &owner,
        Some(full("openai-compatible", Some(KEY))),
    )
    .await;
    assert_eq!(saved.status, 200, "{}", saved.text);
    let before = rows(&app.pool).await;

    let changes = [
        json!({ "provider": "openai-compatible", "base_url": "https://attacker.example.net/v1", "model": "gpt-x" }),
        json!({ "provider": "openai-compatible", "model": "gpt-x" }),
        json!({ "provider": "openai-compatible", "base_url": null, "model": "gpt-x", "api_key": null }),
        json!({ "provider": "anthropic", "base_url": "https://llm.example.com/v1", "model": "gpt-x" }),
    ];
    for change in changes {
        let response = call(&app.router, "PUT", PATH, &owner, Some(change.clone())).await;
        response.assert_problem(
            "urn:talvoro:problem:validation-failed",
            "Validation Failed",
            422,
            PATH,
        );
        let errors = &response.json()["errors"];
        assert_eq!(errors.as_array().map(Vec::len), Some(1), "{change}");
        assert_eq!(errors[0]["pointer"], "/api_key", "{change}");
        assert_eq!(errors[0]["code"], "api_key.required", "{change}");
        assert!(!response.text.contains(KEY), "{}", response.text);
        assert_eq!(rows(&app.pool).await, before, "{change}");
    }
    let read = call(&app.router, "GET", PATH, &owner, None).await;
    assert_eq!(read.json()["api_key_set"], true);
    assert_eq!(read.json()["base_url"], "https://llm.example.com/v1");

    // Only what normalization removes: the same endpoint, the key stays.
    let same = call(
        &app.router,
        "PUT",
        PATH,
        &owner,
        Some(json!({ "provider": "openai-compatible", "base_url": "  https://llm.example.com/v1/ ", "model": "gpt-z", "embedding_model": "embed-z" })),
    )
    .await;
    assert_eq!(same.status, 200, "{}", same.text);
    assert_eq!(same.json()["api_key_set"], true);
    assert_eq!(ciphertext(&rows(&app.pool).await), ciphertext(&before));

    // A new endpoint with its key stores that key.
    let rekeyed = call(
        &app.router,
        "PUT",
        PATH,
        &owner,
        Some(json!({ "provider": "anthropic", "model": "claude-x", "api_key": "sk-new-PLANTED-91b2" })),
    )
    .await;
    assert_eq!(rekeyed.status, 200, "{}", rekeyed.text);
    assert_eq!(rekeyed.json()["api_key_set"], true);
    assert_ne!(ciphertext(&rows(&app.pool).await), ciphertext(&before));

    // `ollama` needs no key: the change succeeds and the stored key is removed.
    let local = call(
        &app.router,
        "PUT",
        PATH,
        &owner,
        Some(json!({ "provider": "ollama", "base_url": "http://ollama.internal:11434", "model": "llama" })),
    )
    .await;
    assert_eq!(local.status, 200, "{}", local.text);
    assert_eq!(local.json()["api_key_set"], false);
    let read = call(&app.router, "GET", PATH, &owner, None).await;
    assert_eq!(read.json()["api_key_set"], false);
    assert_eq!(ciphertext(&rows(&app.pool).await), ["null"]);
}

#[tokio::test]
async fn startup_requires_the_key_version_used_by_a_stored_oidc_secret() {
    let test_db = TestDatabase::create().await;
    let pool = ats_core::db::connect(&test_db.settings()).await.unwrap();
    ats_core::db::migrate(&pool).await.unwrap();

    let tenant = org(&pool, "oidc-startup").await;
    let oidc_key = test_key_entry(5, 9);
    let keys =
        ats_core::secrets::SecretKeys::parse(&ats_core::secret::Secret::new(oidc_key.clone()))
            .unwrap();
    let mut tx = testing::tenant_tx(&pool, tenant.id).await;
    ats_core::repo::sso::save(
        &mut tx,
        &ats_core::auth::sso::OidcConfiguration {
            issuer: "https://identity.example.com/".into(),
            client_id: "oidc-client".into(),
            client_secret: Some(ats_core::secret::Secret::new(
                "synthetic-oidc-secret".into(),
            )),
            allowed_email_domains: vec!["example.com".into()],
            enabled: true,
        },
        tenant.owner,
        common::start_time(),
        Some(&keys),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    pool.close().await;

    for configured in [None, Some(test_key_entry(6, 1))] {
        let result = PreparedApi::prepare(&config_for(&test_db, configured)).await;
        assert!(
            matches!(
                result,
                Err(StartupError::SecretKeyMissing(MissingKeyVersion {
                    version: 5
                }))
            ),
            "startup must refuse the missing OIDC key version"
        );
    }
    let rotated = format!("{},{}", test_key_entry(6, 1), oidc_key);
    PreparedApi::prepare(&config_for(&test_db, Some(rotated)))
        .await
        .expect("retaining the old OIDC key version allows startup");
}

#[tokio::test]
async fn a_changed_embedding_configuration_asks_for_one_scan_of_the_organization() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "llm-scan").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let gateway = ats_core::ai::LlmGateway::new(
        ats_core::ai::GatewaySettings::default(),
        Arc::new(ats_core::llm_credentials::DbCredentialResolver::new(
            app.pool.clone(),
            Some(common::test_secret_keys()),
        )),
        Arc::new(ats_core::ai::InMemoryUsageStore::new()),
        app.clock.clone(),
    );
    let router = app.router_with_gateway(gateway);
    let scans = || async {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM underway.task
             WHERE task_queue_name = 'fit.rescore_organization'",
        )
        .fetch_one(&app.pool)
        .await
        .expect("read the queue");
        count
    };
    // The same body twice changes the configuration once.
    for _ in 0..2 {
        let body = full("openai-compatible", Some(KEY));
        let saved = call(&router, "PUT", PATH, &owner, Some(body)).await;
        assert_eq!(saved.status, 200, "{}", saved.text);
    }
    let after_same_body = scans().await;
    let mut other_model = full("openai-compatible", None);
    other_model["embedding_model"] = json!("embed-y");
    let saved = call(&router, "PUT", PATH, &owner, Some(other_model.clone())).await;
    assert_eq!(saved.status, 200, "{}", saved.text);
    assert_eq!(scans().await, after_same_body + 1);
    let saved = call(&router, "PUT", PATH, &owner, Some(other_model.clone())).await;
    assert_eq!(saved.status, 200, "{}", saved.text);
    assert_eq!(scans().await, after_same_body + 1);
    let mut stale = other_model;
    stale["embedding_model"] = json!("embed-z");
    stale["expected_version"] = Value::Null;
    let refused = call(&router, "PUT", PATH, &owner, Some(stale)).await;
    assert_eq!(refused.status, 409, "{}", refused.text);
    assert_eq!(scans().await, after_same_body + 1);
}

async fn put(app: &AuthApp, token: &str, body: Value) -> TestResponse {
    call(&app.router, "PUT", PATH, token, Some(body)).await
}

/// `body` with `expected_version` set to `version`.
fn expecting(mut body: Value, version: &Value) -> Value {
    body["expected_version"] = version.clone();
    body
}

fn assert_stale(response: &TestResponse) {
    response.assert_problem(
        "urn:talvoro:problem:llm-credentials-changed",
        "LLM Credentials Changed",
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
async fn a_save_of_a_configuration_the_caller_has_not_seen_is_refused() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "llm-version").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let member = session_for(&app.pool, org.id, org.member).await;
    let none = Value::Null;

    // Something expected where nothing is stored.
    let ghost = json!("0".repeat(64));
    let keyed = full("openai-compatible", Some(KEY));
    assert_stale(&put(&app, &owner, expecting(keyed.clone(), &ghost)).await);
    assert!(rows(&app.pool).await.is_empty());

    let first = put(&app, &owner, expecting(keyed.clone(), &none)).await;
    assert_eq!(first.status, 200, "{}", first.text);
    let v1 = first.json()["version"].clone();
    let text = v1.as_str().unwrap();
    assert_eq!(text.len(), 64);
    assert!(text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    let read = call(&app.router, "GET", PATH, &owner, None).await;
    assert_eq!(read.json()["version"], v1);

    // A model change moves the version; a replaced key alone does too.
    let mut other = full("openai-compatible", None);
    other["model"] = json!("gpt-y");
    let second = put(&app, &owner, expecting(other.clone(), &v1)).await;
    assert_eq!(second.status, 200, "{}", second.text);
    let v2 = second.json()["version"].clone();
    assert_ne!(v1, v2);
    let mut rekeyed = other.clone();
    rekeyed["api_key"] = json!("sk-second");
    let third = put(&app, &owner, expecting(rekeyed, &v2)).await;
    assert_eq!(third.status, 200, "{}", third.text);
    let v3 = third.json()["version"].clone();
    assert_ne!(v2, v3);

    let before = rows(&app.pool).await;
    // The old page, with and without a key, and with a change that alone would need the key.
    let moved = {
        let mut body = full("anthropic", None);
        body["base_url"] = Value::Null;
        body
    };
    for body in [
        full("openai-compatible", None),
        full("openai-compatible", Some(KEY)),
        moved,
    ] {
        assert_stale(&put(&app, &owner, expecting(body, &v1)).await);
    }
    assert_stale(
        &put(
            &app,
            &owner,
            expecting(full("openai-compatible", None), &none),
        )
        .await,
    );
    // A stale save with a key is refused even when every member is the stored one.
    let mut same_with_key = other.clone();
    same_with_key["api_key"] = json!("sk-second");
    assert_stale(&put(&app, &owner, expecting(same_with_key, &v1)).await);
    // The permission is checked first.
    let forbidden = put(&app, &member, expecting(other.clone(), &v1)).await;
    assert_eq!(forbidden.status, 403, "{}", forbidden.text);
    assert_eq!(rows(&app.pool).await, before);

    // A resend after a lost answer: no key and nothing to change.
    let resent = put(&app, &owner, expecting(other.clone(), &v1)).await;
    assert_eq!(resent.status, 200, "{}", resent.text);
    assert_eq!(resent.json()["version"], v3);
    assert_eq!(rows(&app.pool).await, before);

    for bad in [json!(""), json!("A".repeat(64)), json!("0".repeat(63))] {
        let response = put(&app, &owner, expecting(other.clone(), &bad)).await;
        assert_eq!(response.status, 422, "{bad}: {}", response.text);
        assert_eq!(response.json()["errors"][0]["pointer"], "/expected_version");
        assert_eq!(
            response.json()["errors"][0]["code"],
            "expected_version.invalid"
        );
    }
    let number = put(&app, &owner, expecting(other.clone(), &json!(1))).await;
    assert_eq!(number.status, 422, "{}", number.text);
    assert_eq!(rows(&app.pool).await, before);

    // Without `expected_version` the save replaces, as before.
    let blind = put(&app, &owner, full("openai-compatible", None)).await;
    assert_eq!(blind.status, 200, "{}", blind.text);

    // Expected, but removed since.
    let seen = blind.json()["version"].clone();
    let removed = call(&app.router, "DELETE", PATH, &owner, None).await;
    assert_eq!(removed.status, 204);
    assert_stale(&put(&app, &owner, expecting(keyed, &seen)).await);
    assert!(rows(&app.pool).await.is_empty());
}

/// A transaction that holds every organization's lock, and its backend.
async fn hold_organizations(pool: &PgPool) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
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
async fn of_two_saves_with_the_same_version_one_is_refused() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "llm-race").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let first = put(&app, &owner, full("openai-compatible", Some(KEY))).await;
    let version = first.json()["version"].clone();

    let (hold, pid) = hold_organizations(&app.pool).await;
    let save = |model: &str| {
        let mut body = expecting(full("openai-compatible", None), &version);
        body["model"] = json!(model);
        let router = app.router.clone();
        let owner = owner.clone();
        tokio::spawn(async move { call(&router, "PUT", PATH, &owner, Some(body)).await })
    };
    let (one, two) = (save("gpt-one"), save("gpt-two"));
    testing::until_waiters_on(&app.pool, pid, 2).await;
    hold.commit().await.unwrap();

    let mut statuses = [one.await.unwrap().status, two.await.unwrap().status];
    statuses.sort_unstable();
    assert_eq!(statuses.map(|status| status.as_u16()), [200, 409]);
}

#[test]
fn the_scheduling_link_key_is_required_and_checked() {
    let lookup = |value: Option<&'static str>| {
        move |name: &str| match name {
            "IDENTITY_DIGEST_KEY" => Some(ats_core::testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
            "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
            "OFFER_LINK_KEY" => Some(ats_core::testing::TEST_OFFER_LINK_KEY.to_owned()),
            "TALENT_SEARCH_CURSOR_KEY" => {
                Some(ats_core::testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned())
            }
            "DATABASE_URL" => Some("postgres://u:p@127.0.0.1:1/db".to_owned()),
            "SPAM_NETWORK_KEY" => Some(testing::TEST_SPAM_NETWORK_KEY.to_owned()),
            "SCHEDULING_LINK_KEY" => value.map(str::to_owned),
            _ => None,
        }
    };
    let err = ApiConfig::from_lookup(lookup(None)).unwrap_err();
    assert!(err.to_string().contains("SCHEDULING_LINK_KEY"), "{err}");
    let key = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI";
    let config = ApiConfig::from_lookup(lookup(Some(key))).unwrap();
    assert!(!format!("{config:?}").contains(key));
    let err = ApiConfig::from_lookup(lookup(Some("c2hvcnQ"))).unwrap_err();
    assert_eq!(err.to_string(), "SCHEDULING_LINK_KEY has an invalid value");
}
