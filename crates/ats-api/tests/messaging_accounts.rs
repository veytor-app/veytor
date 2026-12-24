//! ATS-008 S1a: `GET` and `POST /v1/messaging/accounts`, `PATCH` and `POST …/disable` on one
//! account (async screening spec §5.1, §7.3; ADR 0018 A1).
//!
//! - AC 1: the two tables and the account rules of the schema.
//! - AC 3: secrets are encrypted and bound to their organization and column, write-only, and
//!   never in a response, an audit row, or a log; `503 encryption-not-configured` without keys;
//!   one active account per kind; a disabled account stays disabled.
//! - AC 5: owners and admins manage accounts; every other role and every key gets `403`.
//! - AC 6: audit rows carry IDs and field names only.
//! - ADR 0018 A1: the provider check runs outside any lock and the write commits only while the
//!   account is the one it read; a provider account belongs to one organization.
//! - ADR 0007 §1: the write re-reads the caller under the locks.

mod common;

use std::sync::{Arc, Mutex};

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_core::auth::{OrgRole, SessionSettings, UserStatus};
use ats_core::business_units::FieldIssue;
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::messaging::ChannelKind;
use ats_core::messaging::accounts::{
    ACCESS_COLUMN, AccountCheck, AccountValidator, AccountValidators, TemplateLanguages,
    TemplateSet, Templates, WEBHOOK_COLUMN, decrypt_secret,
};
use ats_core::secrets::DecryptError;
use ats_core::testing::{self, pipeline::insert_application};
use axum::Router;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::Notify;

use common::{AuthApp, ORIGIN, TestResponse, call, session_for};

const PATH: &str = "/v1/messaging/accounts";
const ACCESS: &str = "EAAG-CANARY-access-9c1f";
const APP_SECRET: &str = "CANARY-app-secret-5be7";
const SMS_TOKEN: &str = "CANARY-twilio-auth-token-77aa";
const WABA: &str = "2233445566";
const SID: &str = concat!("AC", "0123456789abcdef0123456789abcdef");

struct Org {
    id: OrganizationId,
    owner: UserId,
    admin: UserId,
    recruiter: UserId,
    interviewer: UserId,
}

async fn org(pool: &PgPool, slug: &str) -> Org {
    let (id, unit) = testing::create_organization(pool, slug).await;
    let user = |role, name: &str| {
        let email = format!("{name}.{slug}@example.com");
        async move { testing::insert_user(pool, id, &email, role, None).await }
    };
    let recruiter = user(OrgRole::Member, "recruiter").await;
    let interviewer = user(OrgRole::Member, "interviewer").await;
    testing::insert_membership(
        pool,
        id,
        recruiter,
        unit,
        ats_core::auth::permissions::BusinessUnitRole::Recruiter,
    )
    .await;
    testing::insert_membership(
        pool,
        id,
        interviewer,
        unit,
        ats_core::auth::permissions::BusinessUnitRole::Interviewer,
    )
    .await;
    Org {
        id,
        owner: user(OrgRole::Owner, "owner").await,
        admin: user(OrgRole::Admin, "admin").await,
        recruiter,
        interviewer,
    }
}

fn whatsapp(waba: &str, webhook: &str) -> Value {
    json!({
        "kind": "whatsapp",
        "display_name": " Main WhatsApp ",
        "sender_id": "109876543210",
        "provider_account_id": waba,
        "access_secret": ACCESS,
        "webhook_secret": webhook,
    })
}

fn sms(sid: &str) -> Value {
    json!({
        "kind": "sms",
        "display_name": "US SMS",
        "sender_id": "+15551230000",
        "provider_account_id": sid,
        "access_secret": SMS_TOKEN,
    })
}

fn templates() -> Value {
    json!({
        "opening": { "name": "screening_opening", "languages": { "en-US": "en_US", "pt-BR": "pt_BR" } },
        "resume": { "name": "screening_resume", "languages": { "en-US": "en_US", "pt-BR": "pt_BR" } },
    })
}

fn account_state(app: &AuthApp, validators: AccountValidators, keys: bool) -> AppState {
    let mut state = AppState::new(app.pool.clone(), ats_core::testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_passwords(app.passwords.clone())
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            sessions: SessionSettings::default(),
            trusted_proxies: Vec::new(),
        })
        .with_account_validators(validators);
    if keys {
        state.secrets = Some(common::test_secret_keys());
        state.screening_hash_key = Some(ats_core::testing::screening_hash_key());
    }
    state
}

fn router(app: &AuthApp, validators: AccountValidators, keys: bool) -> Router {
    ats_api::app::router(account_state(app, validators, keys), LayerConfig::default())
}

fn account_uri(account: &Value) -> String {
    format!("{PATH}/{}", account["id"].as_str().unwrap())
}

async fn rows(pool: &PgPool) -> String {
    testing::snapshot(pool, "messaging_channel_accounts")
        .await
        .join("\n")
}

fn hex(text: &str) -> String {
    text.bytes().map(|b| format!("{b:02x}")).collect()
}

/// No plaintext secret, in clear or in hex, in `text`.
fn assert_no_secrets(text: &str) {
    for secret in [ACCESS, APP_SECRET, SMS_TOKEN] {
        assert!(!text.contains(secret), "{secret} in {text}");
        assert!(!text.contains(&hex(secret)), "hex of {secret} in {text}");
    }
    assert!(!text.contains("CANARY"), "{text}");
}

fn problem(response: &TestResponse, status: u16, slug: &str) {
    assert_eq!(response.status, status, "{}", response.text);
    assert_eq!(
        response.json()["type"],
        format!("urn:talvoro:problem:{slug}"),
        "{}",
        response.text
    );
}

fn validation_pointers(response: &TestResponse) -> Vec<(String, String)> {
    assert_eq!(response.status, 422, "{}", response.text);
    response.json()["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["pointer"].as_str().unwrap().to_owned(),
                e["code"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

/// The stored bytes of `column` of the only account, read in system scope (`row_to_json` writes
/// a `bytea` as `\x` and hexadecimal digits).
async fn stored_bytes(pool: &PgPool, column: &str) -> Vec<u8> {
    let rows = testing::snapshot(pool, "messaging_channel_accounts").await;
    let row: Value = serde_json::from_str(&rows[0]).expect("a row");
    let text = row[column].as_str().expect("a bytea column");
    let digits = text.strip_prefix("\\x").expect("hex bytea");
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).expect("hex"))
        .collect()
}

async fn revision(pool: &PgPool, id: &str) -> i64 {
    let rows = testing::snapshot(pool, "messaging_channel_accounts").await;
    rows.iter()
        .map(|row| serde_json::from_str::<Value>(row).unwrap())
        .find(|row| row["id"] == id)
        .map(|row| row["verification_revision"].as_i64().unwrap())
        .expect("the account")
}

async fn audit_rows(pool: &PgPool) -> Vec<Value> {
    testing::snapshot(pool, "audit_logs")
        .await
        .iter()
        .map(|row| serde_json::from_str::<Value>(row).unwrap())
        .filter(|row| {
            row["action"]
                .as_str()
                .is_some_and(|a| a.starts_with("messaging."))
        })
        .collect()
}

#[tokio::test]
async fn owners_and_admins_manage_accounts_and_never_see_a_secret() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-a").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let admin = session_for(&app.pool, org.id, org.admin).await;

    let created = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    assert_eq!(
        created.headers.get("cache-control").unwrap(),
        "no-store",
        "the one-time token is never cached"
    );
    let account = created.json();
    assert_eq!(account["kind"], "whatsapp");
    assert_eq!(account["adapter"], "whatsapp_cloud");
    assert_eq!(account["display_name"], "Main WhatsApp");
    assert_eq!(account["status"], "active");
    assert_eq!(account["has_access_secret"], true);
    assert_eq!(account["has_webhook_secret"], true);
    assert_eq!(account["templates"], json!({}));
    assert_eq!(
        account["webhook_url"],
        format!(
            "{ORIGIN}/v1/webhooks/messaging/whatsapp_cloud/{}",
            account["id"].as_str().unwrap()
        )
    );
    let token = account["verify_token"].as_str().expect("shown once");
    assert_eq!(token.len(), 43);
    assert_no_secrets(&created.text);
    let stored = rows(&app.pool).await;
    assert_no_secrets(&stored);
    assert!(
        !stored.contains(token),
        "the verify token is stored encrypted"
    );
    assert!(!stored.contains(&hex(token)), "{stored}");

    // The list shows the account without the token or any secret; an admin reads it too.
    let listed = call(&app.router, "GET", PATH, &admin, None).await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    assert_no_secrets(&listed.text);
    assert!(!listed.text.contains(token), "{}", listed.text);
    let items = listed.json()["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert!(items[0].get("verify_token").is_none());
    assert_eq!(items[0]["id"], account["id"]);

    // An SMS account has no webhook secret and no verify token.
    let sms_account = call(&app.router, "POST", PATH, &admin, Some(sms(SID))).await;
    assert_eq!(sms_account.status, 201, "{}", sms_account.text);
    let sms_body = sms_account.json();
    assert_eq!(sms_body["adapter"], "twilio");
    assert_eq!(sms_body["has_webhook_secret"], false);
    assert!(sms_body.get("verify_token").is_none());
    assert_no_secrets(&rows(&app.pool).await);
}

#[tokio::test]
async fn secrets_are_bound_to_their_organization_and_column() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-bound").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let created = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let access = stored_bytes(&app.pool, "access_secret").await;
    let webhook = stored_bytes(&app.pool, "webhook_secret").await;
    let keys = common::test_secret_keys();
    let other = OrganizationId::new();
    assert_eq!(
        decrypt_secret(Some(&keys), org.id, ACCESS_COLUMN, &access)
            .unwrap()
            .expose(),
        ACCESS
    );
    // Copied to another organization's row, or to another column, a ciphertext does not decrypt.
    for (organization, column, stored) in [
        (other, ACCESS_COLUMN, &access),
        (org.id, WEBHOOK_COLUMN, &access),
        (other, WEBHOOK_COLUMN, &webhook),
    ] {
        assert!(
            matches!(
                decrypt_secret(Some(&keys), organization, column, stored),
                Err(ats_core::messaging::accounts::SecretError::Decrypt(
                    DecryptError::Rejected
                ))
            ),
            "{column}"
        );
    }
}

#[tokio::test]
async fn without_encryption_keys_nothing_is_stored() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-nokeys").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let bare = router(&app, AccountValidators::default(), false);
    let refused = call(
        &bare,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await;
    problem(&refused, 503, "encryption-not-configured");
    assert_no_secrets(&refused.text);
    assert_eq!(rows(&app.pool).await, "");

    // A patch that submits a secret is refused the same way; one that does not still works.
    let created = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await;
    let account = created.json();
    let before = rows(&app.pool).await;
    let refused = call(
        &bare,
        "PATCH",
        &account_uri(&account),
        &owner,
        Some(json!({ "access_secret": "CANARY-new" })),
    )
    .await;
    problem(&refused, 503, "encryption-not-configured");
    assert_eq!(rows(&app.pool).await, before);
    let renamed = call(
        &bare,
        "PATCH",
        &account_uri(&account),
        &owner,
        Some(json!({ "display_name": "Renamed" })),
    )
    .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
}

/// A request authenticated by a Bearer key, with the public `Origin` left out as a key client
/// would.
async fn key_call(
    router: &Router,
    method: &str,
    uri: &str,
    key: &str,
    body: Option<Value>,
) -> TestResponse {
    let builder = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {key}"));
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(axum::body::Body::empty()).unwrap(),
    };
    common::send(router, common::from_peer(request, common::PEER)).await
}

#[tokio::test]
async fn every_other_role_and_every_key_is_refused() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-roles").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let created = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await;
    let account = created.json();
    let uri = account_uri(&account);
    let key = call(
        &app.router,
        "POST",
        "/v1/api-keys",
        &owner,
        Some(json!({ "name": "admin key", "grant": { "role": "admin" } })),
    )
    .await
    .json()["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let before = rows(&app.pool).await;
    let operations = || {
        [
            ("GET", PATH.to_owned(), None),
            ("POST", PATH.to_owned(), Some(sms(SID))),
            ("PATCH", uri.clone(), Some(json!({ "display_name": "x" }))),
            ("POST", format!("{uri}/disable"), None),
        ]
    };
    for (who, token) in [
        (
            "recruiter",
            session_for(&app.pool, org.id, org.recruiter).await,
        ),
        (
            "interviewer",
            session_for(&app.pool, org.id, org.interviewer).await,
        ),
    ] {
        for (method, path, body) in operations() {
            let response = call(&app.router, method, &path, &token, body).await;
            assert_eq!(
                response.status, 403,
                "{who} {method} {path}: {}",
                response.text
            );
        }
    }
    // An organization-wide admin key holds `screening.read`, never `messaging.manage`.
    for (method, path, body) in operations() {
        let response = key_call(&app.router, method, &path, &key, body).await;
        assert_eq!(
            response.status, 403,
            "key {method} {path}: {}",
            response.text
        );
    }
    assert_eq!(rows(&app.pool).await, before);
    // Without a credential: 401.
    let anonymous = common::send(
        &app.router,
        common::session_request("GET", PATH, None, None),
    )
    .await;
    assert_eq!(anonymous.status, 401);
}

#[tokio::test]
async fn one_active_account_per_kind_and_a_provider_account_has_one_owner() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-unique").await;
    let rival = self::org(&app.pool, "wa-rival").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let rival_owner = session_for(&app.pool, rival.id, rival.owner).await;
    let first = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await;
    assert_eq!(first.status, 201, "{}", first.text);
    let first = first.json();

    // A second active account of the kind: 409, nothing stored.
    let second = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp("9988776655", "other-secret")),
    )
    .await;
    problem(&second, 409, "conflict");
    assert_eq!(
        testing::snapshot(&app.pool, "messaging_channel_accounts")
            .await
            .len(),
        1
    );

    // Another organization can use neither the same business account nor the same app secret,
    // whatever the case of the ID; the answer names no owner.
    let same_account = call(
        &app.router,
        "POST",
        PATH,
        &rival_owner,
        Some(whatsapp(WABA, "rival-secret")),
    )
    .await;
    assert_eq!(
        validation_pointers(&same_account),
        [(
            "/provider_account_id".to_owned(),
            "provider_account_id.unavailable".to_owned()
        )]
    );
    let same_secret = call(
        &app.router,
        "POST",
        PATH,
        &rival_owner,
        Some(whatsapp("1112223334", APP_SECRET)),
    )
    .await;
    assert_eq!(
        validation_pointers(&same_secret),
        [(
            "/webhook_secret".to_owned(),
            "webhook_secret.unavailable".to_owned()
        )]
    );
    for refused in [&same_account, &same_secret] {
        assert!(!refused.text.contains("wa-unique"), "{}", refused.text);
        assert!(
            !refused.text.contains(&org.id.to_string()),
            "{}",
            refused.text
        );
    }
    // The business account ID is compared without regard to case: the rival's SMS account holds
    // this SID, so the first organization cannot take it in capitals.
    let rival_sms = call(
        &app.router,
        "POST",
        PATH,
        &rival_owner,
        Some(sms(concat!("AC", "fedcba9876543210fedcba9876543210"))),
    )
    .await;
    assert_eq!(rival_sms.status, 201, "{}", rival_sms.text);
    let clash = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(sms(concat!("AC", "FEDCBA9876543210FEDCBA9876543210"))),
    )
    .await;
    assert_eq!(
        validation_pointers(&clash),
        [(
            "/provider_account_id".to_owned(),
            "provider_account_id.unavailable".to_owned()
        )]
    );

    // Disabling frees the kind but never the provider account.
    let disabled = call(
        &app.router,
        "POST",
        &format!("{}/disable", account_uri(&first)),
        &owner,
        None,
    )
    .await;
    assert_eq!(disabled.status, 200, "{}", disabled.text);
    assert_eq!(disabled.json()["status"], "disabled");
    let again = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, "fresh-secret")),
    )
    .await;
    assert_eq!(
        validation_pointers(&again),
        [(
            "/provider_account_id".to_owned(),
            "provider_account_id.unavailable".to_owned()
        )]
    );
    let replacement = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp("5556667778", "fresh-secret")),
    )
    .await;
    assert_eq!(replacement.status, 201, "{}", replacement.text);
}

#[tokio::test]
async fn invalid_accounts_are_rejected_with_codes_and_echo_nothing() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-invalid").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let mut body = whatsapp("not-digits", "");
    body["display_name"] = json!("");
    body["sender_id"] = json!("CANARY-sender");
    body["access_secret"] = json!("");
    body["templates"] = json!({ "opening": { "name": "Bad Name", "languages": { "en-US": "en_US", "pt-BR": "pt-BR" } } });
    let response = call(&app.router, "POST", PATH, &owner, Some(body)).await;
    let pointers: Vec<String> = validation_pointers(&response)
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    for pointer in [
        "/display_name",
        "/sender_id",
        "/provider_account_id",
        "/access_secret",
        "/webhook_secret",
        "/templates/opening/name",
        "/templates/opening/languages/pt-BR",
    ] {
        assert!(
            pointers.iter().any(|p| p == pointer),
            "{pointer}: {pointers:?}"
        );
    }
    assert!(!response.text.contains("CANARY"), "{}", response.text);

    // Unknown members, a kind without an account, and members of the wrong kind.
    for body in [
        json!({ "kind": "whatsapp" }),
        json!({ "kind": "email", "display_name": "x", "sender_id": "1", "provider_account_id": "1", "access_secret": "x" }),
        json!({ "kind": "sms", "display_name": "x", "sender_id": "+15551230000", "provider_account_id": SID, "access_secret": "x", "verify_token": "x" }),
    ] {
        let response = call(&app.router, "POST", PATH, &owner, Some(body)).await;
        assert_eq!(response.status, 422, "{}", response.text);
    }
    let mut with_webhook = sms(SID);
    with_webhook["webhook_secret"] = json!("x");
    with_webhook["templates"] = templates();
    let response = call(&app.router, "POST", PATH, &owner, Some(with_webhook)).await;
    let pointers: Vec<String> = validation_pointers(&response)
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    assert_eq!(pointers, ["/webhook_secret", "/templates"]);
    assert_eq!(rows(&app.pool).await, "");
}

#[tokio::test]
async fn a_patch_keeps_omitted_secrets_and_bumps_the_revision_only_for_verification_material() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-patch").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let account = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await
    .json();
    let uri = account_uri(&account);
    let id = account["id"].as_str().unwrap();
    assert_eq!(revision(&app.pool, id).await, 1);
    let cipher = |pool: PgPool| async move { stored_bytes(&pool, "access_secret").await };
    let before = cipher(app.pool.clone()).await;

    // A name and templates: the secrets stay, the revision stays.
    app.clock
        .set(common::start_time() + jiff::SignedDuration::from_secs(60));
    let renamed = call(
        &app.router,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "display_name": "  Renamed ", "templates": templates() })),
    )
    .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
    assert_eq!(renamed.json()["display_name"], "Renamed");
    assert_eq!(renamed.json()["templates"], templates());
    assert_eq!(renamed.json()["updated_at"], "2026-11-30T10:01:00Z");
    assert_eq!(cipher(app.pool.clone()).await, before);
    assert_eq!(revision(&app.pool, id).await, 1);

    // The same values again change nothing, not even the update time.
    app.clock
        .set(common::start_time() + jiff::SignedDuration::from_secs(120));
    let same = call(
        &app.router,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "display_name": "Renamed" })),
    )
    .await;
    assert_eq!(same.status, 200, "{}", same.text);
    assert_eq!(same.json()["updated_at"], "2026-11-30T10:01:00Z");

    // A new token, a new routing identity: the revision advances once per change.
    let rotated = call(
        &app.router,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "access_secret": "CANARY-rotated" })),
    )
    .await;
    assert_eq!(rotated.status, 200, "{}", rotated.text);
    assert_ne!(cipher(app.pool.clone()).await, before);
    assert_eq!(revision(&app.pool, id).await, 2);
    let moved = call(
        &app.router,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "sender_id": "555000111222" })),
    )
    .await;
    assert_eq!(moved.status, 200, "{}", moved.text);
    assert_eq!(moved.json()["sender_id"], "555000111222");
    assert_eq!(revision(&app.pool, id).await, 3);
    let webhook = call(
        &app.router,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "webhook_secret": "CANARY-new-app-secret" })),
    )
    .await;
    assert_eq!(webhook.status, 200, "{}", webhook.text);
    assert_eq!(revision(&app.pool, id).await, 4);
    assert_no_secrets(&format!("{}{}", rotated.text, rows(&app.pool).await));

    // Not found, malformed IDs, a body that does not fit, and a kind that cannot change.
    let missing = format!("{PATH}/{}", uuid::Uuid::new_v4());
    problem(
        &call(&app.router, "PATCH", &missing, &owner, Some(json!({}))).await,
        404,
        "not-found",
    );
    problem(
        &call(
            &app.router,
            "PATCH",
            &format!("{PATH}/nope"),
            &owner,
            Some(json!({})),
        )
        .await,
        404,
        "not-found",
    );
    for body in [
        json!({ "kind": "sms" }),
        json!({ "unknown": 1 }),
        json!({ "sender_id": "x" }),
    ] {
        assert_eq!(
            call(&app.router, "PATCH", &uri, &owner, Some(body))
                .await
                .status,
            422
        );
    }
    assert_eq!(revision(&app.pool, id).await, 4);
}

/// An SMS session on `account` that waits for its candidate.
async fn open_session_on(app: &AuthApp, org: &Org, account: &str) {
    let unit: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM business_units WHERE organization_id = $1")
            .bind(org.id.as_uuid())
            .fetch_one(&mut *scoped(&app.pool, org.id).await)
            .await
            .unwrap();
    let unit = BusinessUnitId::from_uuid(unit);
    let candidate = testing::insert_candidate(
        &app.pool,
        org.id,
        unit,
        org.owner,
        "Candidate",
        "candidate@example.com",
        common::start_time(),
    )
    .await;
    let application = insert_application(
        &app.pool,
        org.id,
        unit,
        candidate,
        org.owner,
        common::start_time(),
    )
    .await;
    let mut tx = scoped(&app.pool, org.id).await;
    sqlx::query(
        "INSERT INTO messaging_sessions
             (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
              channel, account_id, recipient_address, address_hash, contact_permission, locale,
              status, ai_review, questions_snapshot, notice_snapshot, started_by, started_at)
         VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, 'sms', $6::uuid, '+15550001111',
             decode(repeat('ab', 32), 'hex'), '{}', 'en-US', 'initiated', 'pending', '[]', '[]',
             '{}', now())",
    )
    .bind(org.id.as_uuid())
    .bind(unit.as_uuid())
    .bind(application.job_id)
    .bind(application.application_id)
    .bind(candidate.as_uuid())
    .bind(account)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn scoped(
    pool: &PgPool,
    organization: OrganizationId,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(organization.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

#[tokio::test]
async fn the_routing_identity_cannot_change_while_a_session_is_open() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "sms-open").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let account = call(&app.router, "POST", PATH, &owner, Some(sms(SID)))
        .await
        .json();
    let uri = account_uri(&account);
    open_session_on(&app, &org, account["id"].as_str().unwrap()).await;
    let before = rows(&app.pool).await;

    let other_sid = concat!("AC", "fedcba9876543210fedcba9876543210");
    for (body, pointers) in [
        (json!({ "sender_id": "+15559990000" }), vec!["/sender_id"]),
        (
            json!({ "provider_account_id": other_sid, "display_name": "Moved" }),
            vec!["/provider_account_id"],
        ),
        (
            json!({ "sender_id": "+15559990000", "provider_account_id": other_sid }),
            vec!["/sender_id", "/provider_account_id"],
        ),
    ] {
        let refused = call(&app.router, "PATCH", &uri, &owner, Some(body)).await;
        let found: Vec<String> = validation_pointers(&refused)
            .into_iter()
            .map(|(pointer, code)| {
                assert_eq!(code, "session_open");
                pointer
            })
            .collect();
        assert_eq!(found, pointers);
    }
    assert_eq!(rows(&app.pool).await, before);

    // The same routing identity and a new secret leave the sessions where they are.
    let rotated = call(
        &app.router,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "sender_id": "+15551230000", "access_secret": "CANARY-rotated" })),
    )
    .await;
    assert_eq!(rotated.status, 200, "{}", rotated.text);

    let mut tx = scoped(&app.pool, org.id).await;
    sqlx::query("UPDATE messaging_sessions SET status = 'completed', ended_at = now()")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let moved = call(
        &app.router,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "sender_id": "+15559990000" })),
    )
    .await;
    assert_eq!(moved.status, 200, "{}", moved.text);
}

#[tokio::test]
async fn disabling_is_final_idempotent_and_audited() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-disable").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let account = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await
    .json();
    let uri = account_uri(&account);
    let id = account["id"].as_str().unwrap();
    for _ in 0..2 {
        let disabled = call(&app.router, "POST", &format!("{uri}/disable"), &owner, None).await;
        assert_eq!(disabled.status, 200, "{}", disabled.text);
        assert_eq!(disabled.json()["status"], "disabled");
    }
    assert_eq!(revision(&app.pool, id).await, 2, "one change, one revision");
    let changed = call(
        &app.router,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "display_name": "x" })),
    )
    .await;
    problem(&changed, 409, "conflict");
    assert!(rows(&app.pool).await.contains(r#""status":"disabled""#));
    // A direct write cannot bring it back either.
    let mut tx = testing::tenant_tx(&app.pool, org.id).await;
    let revived = testing::try_execute(
        &mut tx,
        "UPDATE messaging_channel_accounts SET status = 'active' WHERE id = $1 AND organization_id = $2",
        id.parse().unwrap(),
        org.id.as_uuid(),
    )
    .await;
    assert!(revived.is_err(), "{revived:?}");
    problem(
        &call(
            &app.router,
            "POST",
            &format!("{PATH}/{}/disable", uuid::Uuid::new_v4()),
            &owner,
            None,
        )
        .await,
        404,
        "not-found",
    );

    // The audit rows: IDs and field names, never a value.
    let rows = audit_rows(&app.pool).await;
    let mut actions: Vec<&str> = rows.iter().map(|r| r["action"].as_str().unwrap()).collect();
    actions.sort_unstable();
    assert_eq!(
        actions,
        ["messaging.account_created", "messaging.account_disabled"]
    );
    for row in &rows {
        assert_eq!(
            row["subject"],
            json!({ "kind": "messaging_account", "id": id })
        );
        assert_eq!(
            row["actor"],
            json!({ "kind": "user", "id": org.owner.to_string() })
        );
        assert_no_secrets(&row.to_string());
        assert!(!row.to_string().contains("Main WhatsApp"), "{row}");
        assert!(!row.to_string().contains(WABA), "{row}");
    }
    let created = rows
        .iter()
        .find(|r| r["action"] == "messaging.account_created")
        .unwrap();
    assert_eq!(created["details"], json!({ "kind": "whatsapp" }));
}

#[tokio::test]
async fn an_update_audit_row_names_fields_only() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-audit").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let account = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await
    .json();
    let updated = call(
        &app.router,
        "PATCH",
        &account_uri(&account),
        &owner,
        Some(
            json!({ "display_name": "Renamed", "access_secret": ACCESS, "templates": templates() }),
        ),
    )
    .await;
    assert_eq!(updated.status, 200, "{}", updated.text);
    let rows = audit_rows(&app.pool).await;
    let update = rows
        .iter()
        .find(|r| r["action"] == "messaging.account_updated")
        .unwrap();
    assert_eq!(
        update["details"],
        json!({ "fields": ["display_name", "access_secret", "templates"] })
    );
    assert_no_secrets(&update.to_string());
    assert!(!update.to_string().contains("Renamed"));
}

/// What the validator was asked: kind, number, business account, token, and templates.
type Seen = (ChannelKind, String, String, String, Templates);

/// A validator that records what it was asked and answers by script.
#[derive(Default)]
struct Scripted {
    seen: Mutex<Vec<Seen>>,
    refuse: Mutex<Vec<FieldIssue>>,
    /// Waits here once it is called, after telling the test that it is.
    gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
}

impl AccountValidator for Scripted {
    fn validate<'a>(
        &'a self,
        check: &'a AccountCheck,
    ) -> ats_core::ai::BoxFuture<'a, Result<(), Vec<FieldIssue>>> {
        Box::pin(async move {
            self.seen.lock().unwrap().push((
                check.kind,
                check.sender_id.clone(),
                check.provider_account_id.clone(),
                check.access_secret.expose().clone(),
                check.templates.clone(),
            ));
            let gate = self.gate.lock().unwrap().take();
            if let Some((entered, release)) = gate {
                entered.notify_one();
                release.notified().await;
            }
            let refuse = self.refuse.lock().unwrap().clone();
            if refuse.is_empty() {
                Ok(())
            } else {
                Err(refuse)
            }
        })
    }
}

fn scripted() -> (Arc<Scripted>, AccountValidators) {
    let validator = Arc::new(Scripted::default());
    let validators = AccountValidators::default()
        .with(ChannelKind::Whatsapp, validator.clone())
        .with(ChannelKind::Sms, validator.clone());
    (validator, validators)
}

#[tokio::test]
async fn the_provider_check_sees_the_effective_account_and_a_refusal_stores_nothing() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-check").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let (validator, validators) = scripted();
    let checked = router(&app, validators, true);

    // Refused: `422` with the validator's pointer, nothing stored, nothing echoed.
    *validator.refuse.lock().unwrap() = vec![FieldIssue {
        pointer: "/templates/opening/languages/en-US",
        code: "template.not_approved",
        message: "The template is not approved.",
    }];
    let mut body = whatsapp(WABA, APP_SECRET);
    body["templates"] = templates();
    let refused = call(&checked, "POST", PATH, &owner, Some(body.clone())).await;
    assert_eq!(
        validation_pointers(&refused),
        [(
            "/templates/opening/languages/en-US".to_owned(),
            "template.not_approved".to_owned()
        )]
    );
    assert_eq!(rows(&app.pool).await, "");

    // Accepted: it saw the submitted values.
    validator.refuse.lock().unwrap().clear();
    let created = call(&checked, "POST", PATH, &owner, Some(body)).await;
    assert_eq!(created.status, 201, "{}", created.text);
    let account = created.json();
    {
        let seen = validator.seen.lock().unwrap();
        let (kind, sender, provider, token, seen_templates) = seen.last().unwrap();
        assert_eq!(*kind, ChannelKind::Whatsapp);
        assert_eq!(
            (sender.as_str(), provider.as_str(), token.as_str()),
            ("109876543210", WABA, ACCESS)
        );
        assert!(seen_templates.opening.is_some());
    }

    // A rename is not checked; a change of templates, number, business account, or token is,
    // against the stored values with the change applied (the stored token is decrypted for it).
    let uri = account_uri(&account);
    let calls = || validator.seen.lock().unwrap().len();
    let before = calls();
    let renamed = call(
        &checked,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "display_name": "Renamed" })),
    )
    .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
    assert_eq!(calls(), before);
    let moved = call(
        &checked,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "sender_id": "555000111222" })),
    )
    .await;
    assert_eq!(moved.status, 200, "{}", moved.text);
    assert_eq!(calls(), before + 1);
    {
        let seen = validator.seen.lock().unwrap();
        let (_, sender, provider, token, seen_templates) = seen.last().unwrap();
        assert_eq!(
            (sender.as_str(), provider.as_str(), token.as_str()),
            ("555000111222", WABA, ACCESS)
        );
        assert_eq!(
            seen_templates.opening,
            Some(TemplateSet {
                name: "screening_opening".to_owned(),
                languages: TemplateLanguages {
                    en_us: "en_US".to_owned(),
                    pt_br: "pt_BR".to_owned()
                },
            })
        );
    }
    // A refused change keeps the stored account as it was.
    let stored_before = rows(&app.pool).await;
    *validator.refuse.lock().unwrap() = vec![FieldIssue {
        pointer: "/access_secret",
        code: "access_secret.rejected",
        message: "The provider rejected the token.",
    }];
    let refused = call(
        &checked,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "access_secret": "CANARY-bad-token" })),
    )
    .await;
    assert_eq!(refused.status, 422, "{}", refused.text);
    assert!(!refused.text.contains("CANARY"));
    assert_eq!(rows(&app.pool).await, stored_before);
}

#[tokio::test]
async fn an_account_that_changed_during_the_provider_check_is_not_overwritten() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-race").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let account = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await
    .json();
    let uri = account_uri(&account);
    let (validator, validators) = scripted();
    let checked = router(&app, validators, true);
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *validator.gate.lock().unwrap() = Some((entered.clone(), release.clone()));

    // The request starts its provider check and waits in it.
    let slow = tokio::spawn({
        let (token, uri) = (owner.clone(), uri.clone());
        async move {
            call(
                &checked,
                "PATCH",
                &uri,
                &token,
                Some(json!({ "templates": templates() })),
            )
            .await
        }
    });
    entered.notified().await;
    // The token is rotated meanwhile.
    let rotated = call(
        &app.router,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "access_secret": "CANARY-rotated" })),
    )
    .await;
    assert_eq!(rotated.status, 200, "{}", rotated.text);
    release.notify_one();
    let late = slow.await.unwrap();
    problem(&late, 409, "conflict");
    let stored: Value =
        serde_json::from_str(&testing::snapshot(&app.pool, "messaging_channel_accounts").await[0])
            .unwrap();
    assert_eq!(
        stored["templates"],
        json!({}),
        "the late write stored nothing"
    );
}

#[tokio::test]
async fn a_rename_during_the_provider_check_is_not_overwritten() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-rename").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let account = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await
    .json();
    let uri = account_uri(&account);
    let (validator, validators) = scripted();
    let checked = router(&app, validators, true);
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *validator.gate.lock().unwrap() = Some((entered.clone(), release.clone()));

    // The request starts its provider check and waits in it.
    let slow = tokio::spawn({
        let (token, uri) = (owner.clone(), uri.clone());
        async move {
            call(
                &checked,
                "PATCH",
                &uri,
                &token,
                Some(json!({ "display_name": "Main WhatsApp", "templates": templates() })),
            )
            .await
        }
    });
    entered.notified().await;
    // The account is renamed meanwhile.
    let rotated = call(
        &app.router,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "display_name": "Renamed" })),
    )
    .await;
    assert_eq!(rotated.status, 200, "{}", rotated.text);
    release.notify_one();
    let late = slow.await.unwrap();
    problem(&late, 409, "conflict");
    let stored: Value =
        serde_json::from_str(&testing::snapshot(&app.pool, "messaging_channel_accounts").await[0])
            .unwrap();
    assert_eq!(stored["display_name"], "Renamed");
    assert_eq!(
        stored["templates"],
        json!({}),
        "the late write stored nothing"
    );
}

#[tokio::test]
async fn a_caller_who_lost_the_session_during_the_check_stores_nothing() {
    let app = AuthApp::new().await;
    let org = org(&app.pool, "wa-gone").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let admin = session_for(&app.pool, org.id, org.admin).await;
    let account = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await
    .json();
    let uri = account_uri(&account);
    let before = rows(&app.pool).await;
    let (validator, validators) = scripted();
    let checked = router(&app, validators, true);
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    *validator.gate.lock().unwrap() = Some((entered.clone(), release.clone()));
    let slow = tokio::spawn({
        let (token, uri) = (admin.clone(), uri.clone());
        async move {
            call(
                &checked,
                "PATCH",
                &uri,
                &token,
                Some(json!({ "templates": templates() })),
            )
            .await
        }
    });
    entered.notified().await;
    testing::set_user_status(&app.pool, org.admin, UserStatus::Deactivated).await;
    release.notify_one();
    let late = slow.await.unwrap();
    problem(&late, 401, "unauthenticated");
    assert_eq!(rows(&app.pool).await, before);
}

#[tokio::test]
async fn writes_work_when_the_database_defaults_to_repeatable_read() {
    let app = AuthApp::with_repeatable_read(None).await;
    let org = org(&app.pool, "wa-rr").await;
    let owner = session_for(&app.pool, org.id, org.owner).await;
    let created = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let uri = account_uri(&created.json());
    let patched = call(
        &app.router,
        "PATCH",
        &uri,
        &owner,
        Some(json!({ "display_name": "x" })),
    )
    .await;
    assert_eq!(patched.status, 200, "{}", patched.text);
    let disabled = call(&app.router, "POST", &format!("{uri}/disable"), &owner, None).await;
    assert_eq!(disabled.status, 200, "{}", disabled.text);
}

#[tokio::test]
async fn another_organizations_account_is_not_found() {
    let app = AuthApp::new().await;
    let one = org(&app.pool, "wa-one").await;
    let two = org(&app.pool, "wa-two").await;
    let owner_one = session_for(&app.pool, one.id, one.owner).await;
    let owner_two = session_for(&app.pool, two.id, two.owner).await;
    let account = call(
        &app.router,
        "POST",
        PATH,
        &owner_one,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await
    .json();
    let uri = account_uri(&account);
    let before = rows(&app.pool).await;
    problem(
        &call(
            &app.router,
            "PATCH",
            &uri,
            &owner_two,
            Some(json!({ "display_name": "x" })),
        )
        .await,
        404,
        "not-found",
    );
    problem(
        &call(
            &app.router,
            "POST",
            &format!("{uri}/disable"),
            &owner_two,
            None,
        )
        .await,
        404,
        "not-found",
    );
    assert_eq!(rows(&app.pool).await, before);
    let listed = call(&app.router, "GET", PATH, &owner_two, None).await;
    assert_eq!(listed.json()["items"], json!([]));
}

#[tokio::test]
async fn absent_or_changed_screening_key_refuses_secret_writes() {
    use ats_core::messaging::hash_key::{HashKey, KEY_VARIABLE};
    use base64::Engine as _;

    let app = AuthApp::new().await;
    let first = org(&app.pool, "hash-first").await;
    let second = org(&app.pool, "hash-second").await;
    let owner = session_for(&app.pool, first.id, first.owner).await;
    let rival = session_for(&app.pool, second.id, second.owner).await;
    let mut state = account_state(&app, AccountValidators::default(), true);
    state.screening_hash_key = None;
    let absent = ats_api::app::router(state.clone(), LayerConfig::default());
    let refused = call(
        &absent,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await;
    problem(&refused, 503, "service-unavailable");
    assert!(rows(&app.pool).await.is_empty());

    let created = call(
        &app.router,
        "POST",
        PATH,
        &owner,
        Some(whatsapp(WABA, APP_SECRET)),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let uri = account_uri(&created.json());
    let before = rows(&app.pool).await;
    let audit_before = audit_rows(&app.pool).await;
    state.screening_hash_key = HashKey::from_lookup(&|name| {
        (name == KEY_VARIABLE).then(|| base64::engine::general_purpose::STANDARD.encode([0x72; 32]))
    })
    .unwrap();
    let changed = ats_api::app::router(state, LayerConfig::default());
    for router in [&absent, &changed] {
        let refused = call(
            router,
            "PATCH",
            &uri,
            &owner,
            Some(json!({"webhook_secret": "CANARY-rotated"})),
        )
        .await;
        problem(&refused, 503, "service-unavailable");
        let refused = call(
            router,
            "POST",
            PATH,
            &rival,
            Some(whatsapp("123456789", APP_SECRET)),
        )
        .await;
        problem(&refused, 503, "service-unavailable");
        assert_no_secrets(&refused.text);
    }
    assert_eq!(rows(&app.pool).await, before);
    assert_eq!(audit_rows(&app.pool).await, audit_before);

    let other = call(
        &app.router,
        "POST",
        PATH,
        &rival,
        Some(whatsapp("123456789", "different-secret")),
    )
    .await;
    assert_eq!(other.status, 201, "{}", other.text);
    let refused = call(
        &app.router,
        "PATCH",
        &account_uri(&other.json()),
        &rival,
        Some(json!({"webhook_secret": APP_SECRET})),
    )
    .await;
    assert_eq!(
        validation_pointers(&refused),
        [(
            "/webhook_secret".to_owned(),
            "webhook_secret.unavailable".to_owned()
        )]
    );
}

#[tokio::test]
async fn account_writes_wait_for_the_target_before_checking_absolute_expiry() {
    use ats_core::auth::sessions;
    use ats_core::ids::ChannelAccountId;
    use ats_core::repo;
    use std::time::Duration;

    for method in ["PATCH", "POST"] {
        let app = AuthApp::new().await;
        let org = org(&app.pool, "account-expiry").await;
        let owner = session_for(&app.pool, org.id, org.owner).await;
        let created = call(
            &app.router,
            "POST",
            PATH,
            &owner,
            Some(whatsapp(WABA, APP_SECRET)),
        )
        .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let account = created.json();
        let id = ChannelAccountId::from_uuid(account["id"].as_str().unwrap().parse().unwrap());
        let uri = if method == "PATCH" {
            account_uri(&account)
        } else {
            format!("{}/disable", account_uri(&account))
        };
        let body = (method == "PATCH").then(|| json!({"display_name": "Late rename"}));
        let start = common::start_time();
        let token = testing::insert_session(&app.pool, org.id, org.admin, start).await;
        let principal = sessions::resolve(&app.pool, &token, start)
            .await
            .unwrap()
            .unwrap();
        let mut tx = testing::tenant_tx(&app.pool, org.id).await;
        let times = repo::sessions::lock_times(&mut tx, principal.0.session_id())
            .await
            .unwrap()
            .unwrap();
        let expiry = times.absolute_expires_at;
        repo::sessions::extend_forward(
            &mut tx,
            principal.0.session_id(),
            times.last_seen_at,
            expiry,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let before = rows(&app.pool).await;
        let audits = audit_rows(&app.pool).await;
        let sessions_before = testing::snapshot(&app.pool, "sessions").await;
        app.clock.set(
            expiry
                .checked_sub(jiff::SignedDuration::from_secs(1))
                .unwrap(),
        );
        let mut held = testing::tenant_tx(&app.pool, org.id).await;
        repo::messaging_accounts::get_for_update(&mut held, id)
            .await
            .unwrap()
            .unwrap();
        let pid = testing::backend_pid(&mut held).await;
        let release = async {
            testing::until_someone_waits_on(&app.pool, pid).await;
            app.clock.set(expiry);
            held.commit().await.unwrap();
        };
        let (refused, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(
                call(
                    &app.router,
                    method,
                    &uri,
                    token.cookie_value(),
                    body.clone()
                ),
                release
            )
        })
        .await
        .expect("request waited for the target account");
        problem(&refused, 401, "unauthenticated");
        assert_eq!(rows(&app.pool).await, before);
        assert_eq!(audit_rows(&app.pool).await, audits);
        assert_eq!(
            testing::snapshot(&app.pool, "sessions").await,
            sessions_before
        );

        let fresh_time = expiry
            .checked_sub(jiff::SignedDuration::from_secs(120))
            .unwrap();
        let fresh = testing::insert_session(&app.pool, org.id, org.admin, fresh_time).await;
        let fresh_principal = sessions::resolve(&app.pool, &fresh, expiry)
            .await
            .unwrap()
            .unwrap();
        let accepted = call(&app.router, method, &uri, fresh.cookie_value(), body).await;
        assert_eq!(accepted.status, 200, "{}", accepted.text);
        let mut tx = testing::tenant_tx(&app.pool, org.id).await;
        let times = repo::sessions::lock_times(&mut tx, fresh_principal.0.session_id())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(times.last_seen_at, expiry);
        tx.commit().await.unwrap();
    }
}

#[test]
fn account_debug_redacts_provider_information_and_one_time_token() {
    use ats_api::routes::messaging_accounts::{
        CreatedMessagingAccount, MessagingAccount, MessagingAccountKind, MessagingAccountStatus,
    };
    let account = MessagingAccount {
        id: uuid::Uuid::new_v4(),
        kind: MessagingAccountKind::Sms,
        adapter: "twilio".to_owned(),
        display_name: "CANARY-display".to_owned(),
        sender_id: "+15551234567".to_owned(),
        provider_account_id: "CANARY-provider".to_owned(),
        templates: Templates::default().into(),
        status: MessagingAccountStatus::Active,
        webhook_url: "https://example.com/webhook".to_owned(),
        has_access_secret: true,
        has_webhook_secret: false,
        created_at: common::start_time().to_string(),
        updated_at: common::start_time().to_string(),
    };
    let created = CreatedMessagingAccount {
        account,
        verify_token: Some("CANARY-token".to_owned()),
    };
    let debug = format!("{created:?} {:?}", created.account);
    assert!(!debug.contains("CANARY"));
    assert!(!debug.contains("+15551234567"));
    assert_eq!(
        serde_json::to_value(created).unwrap()["verify_token"],
        "CANARY-token"
    );
}
