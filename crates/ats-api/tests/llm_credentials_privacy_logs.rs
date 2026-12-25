//! ATS-001 S9a AC 1, REL-08: saving, reading, refusing, and deleting LLM credentials logs its
//! security events with IDs, and no log line or response ever carries the provider key (spec
//! §4, §7.9).
//!
//! Alone in its binary: `tracing` caches each callsite's interest process-wide, so a capturing
//! subscriber must not race other tests.

mod common;

use ats_core::auth::OrgRole;
use ats_core::testing;
use serde_json::json;

use common::{AuthApp, CapturedLogs, call, session_for};

const KEY: &str = "sk-live-LOGMARK-81d2e4";
const PATH: &str = "/v1/llm-credentials";

#[tokio::test]
async fn credential_logs_carry_events_and_never_the_key() {
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let app = AuthApp::new().await;
    let (org, _) = testing::create_organization(&app.pool, "llm-logs").await;
    let owner = testing::insert_user(
        &app.pool,
        org,
        "owner.llm@example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    let token = session_for(&app.pool, org, owner).await;

    let mut texts = Vec::new();
    let saved = call(
        &app.router,
        "PUT",
        PATH,
        &token,
        Some(json!({ "provider": "anthropic", "model": "m", "api_key": KEY })),
    )
    .await;
    assert_eq!(saved.status, 200, "{}", saved.text);
    texts.push(saved.text);
    // An invalid save echoes nothing of the key either.
    let invalid = call(
        &app.router,
        "PUT",
        PATH,
        &token,
        Some(json!({ "provider": "anthropic", "model": "", "api_key": KEY })),
    )
    .await;
    assert_eq!(invalid.status, 422, "{}", invalid.text);
    texts.push(invalid.text);
    let read = call(&app.router, "GET", PATH, &token, None).await;
    assert_eq!(read.status, 200, "{}", read.text);
    let version = read.json()["version"].as_str().unwrap().to_owned();
    texts.push(read.text);
    let deleted = call(&app.router, "DELETE", PATH, &token, None).await;
    assert_eq!(deleted.status, 204, "{}", deleted.text);

    let text = logs.contents();
    for line in [
        "llm_credentials.saved",
        "llm_credentials.deleted",
        "key_replaced=true",
    ] {
        assert!(text.contains(line), "missing {line}:\n{text}");
    }
    assert!(text.contains(&org.to_string()), "{text}");
    assert!(text.contains(&owner.to_string()), "{text}");
    assert!(!text.contains(&version), "{text}");
    texts.push(text);
    for text in texts {
        assert!(!text.contains(KEY), "{text}");
        assert!(!text.contains("LOGMARK"), "{text}");
        assert!(!text.contains("owner.llm@example.com"), "{text}");
    }
}
