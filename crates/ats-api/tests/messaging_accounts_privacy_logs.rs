//! ATS-008 S1a AC 3, REL-08: creating, changing, refusing, and disabling a messaging account
//! logs its security events with IDs, and no log line or response ever carries a provider secret,
//! the account's staff name, or its provider identifiers (async screening spec §4, §7.3).
//!
//! Alone in its binary: `tracing` caches each callsite's interest process-wide, so a capturing
//! subscriber must not race other tests.

mod common;

use ats_core::auth::OrgRole;
use ats_core::testing;
use serde_json::json;

use common::{AuthApp, CapturedLogs, call, session_for};

const PATH: &str = "/v1/messaging/accounts";

#[tokio::test]
async fn account_logs_carry_events_and_never_a_secret() {
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let app = AuthApp::new().await;
    let (org, _) = testing::create_organization(&app.pool, "msg-logs").await;
    let owner = testing::insert_user(
        &app.pool,
        org,
        "owner.msg@example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    let token = session_for(&app.pool, org, owner).await;

    let mut texts = Vec::new();
    let created = call(
        &app.router,
        "POST",
        PATH,
        &token,
        Some(json!({
            "kind": "whatsapp",
            "display_name": "LOGMARK-name",
            "sender_id": "109876543210",
            "provider_account_id": "7788990011",
            "access_secret": "LOGMARK-access-token",
            "webhook_secret": "LOGMARK-app-secret",
        })),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let verify_token = created.json()["verify_token"].as_str().unwrap().to_owned();
    let id = created.json()["id"].as_str().unwrap().to_owned();
    // The one-time token is in the creation response, nowhere else.
    texts.push(created.text.replace(&verify_token, ""));
    let invalid = call(
        &app.router,
        "POST",
        PATH,
        &token,
        Some(json!({
            "kind": "sms",
            "display_name": "LOGMARK-bad",
            "sender_id": "LOGMARK-not-a-number",
            "provider_account_id": "LOGMARK-not-a-sid",
            "access_secret": "LOGMARK-sms-token",
        })),
    )
    .await;
    assert_eq!(invalid.status, 422, "{}", invalid.text);
    texts.push(invalid.text);
    let patched = call(
        &app.router,
        "PATCH",
        &format!("{PATH}/{id}"),
        &token,
        Some(json!({ "access_secret": "LOGMARK-rotated-token" })),
    )
    .await;
    assert_eq!(patched.status, 200, "{}", patched.text);
    texts.push(patched.text);
    let listed = call(&app.router, "GET", PATH, &token, None).await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    texts.push(listed.text);
    let disabled = call(
        &app.router,
        "POST",
        &format!("{PATH}/{id}/disable"),
        &token,
        None,
    )
    .await;
    assert_eq!(disabled.status, 200, "{}", disabled.text);
    texts.push(disabled.text);

    let text = logs.contents();
    for line in [
        "messaging.account_created",
        "messaging.account_updated",
        "messaging.account_disabled",
    ] {
        assert!(text.contains(line), "missing {line}:\n{text}");
    }
    assert!(text.contains(&org.to_string()), "{text}");
    assert!(text.contains(&id), "{text}");
    // No response carries a secret (the staff's own account details are theirs to read).
    for text in &texts {
        for secret in [
            "LOGMARK-access-token",
            "LOGMARK-app-secret",
            "LOGMARK-sms-token",
            "LOGMARK-rotated-token",
        ] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }
    // The log carries no secret, no staff text, no provider identifier, and no address.
    let text = text.replace(&verify_token, "");
    for forbidden in [
        "LOGMARK",
        "7788990011",
        "109876543210",
        "owner.msg@example.com",
    ] {
        assert!(!text.contains(forbidden), "{forbidden} in {text}");
    }
    assert!(
        !logs.contents().contains(&verify_token),
        "the verify token is never logged"
    );
}
