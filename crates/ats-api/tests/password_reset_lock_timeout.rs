//! A reset request whose background task cannot get the user's authorization lock in time
//! still answers `202`, sends nothing, and logs no personal data.
//!
//! Alone in its binary: `tracing` caches each callsite's interest process-wide, so a capturing
//! subscriber must not race other tests.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::email::RecordingEmailSender;
use ats_core::testing;
use common::team::{OWNER_EMAIL, org};
use common::{AuthApp, CapturedLogs, ORIGIN};
use serde_json::json;

const SLUG: &str = "lock-slug-5c2e";

#[tokio::test]
async fn a_lock_timeout_sends_no_email_and_logs_no_personal_data() {
    let logs = CapturedLogs::default();
    let guard = logs.install();
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, SLUG).await;
    let mut state = common::state(app.pool.clone())
        .with_lock_timeout(Duration::from_secs(1))
        .with_clock(app.clock.clone())
        .with_auth(ats_api::app::AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            ..ats_api::app::AuthConfig::default()
        });
    state.email = app.email.clone();
    state.background = app.background.clone();
    let router = ats_api::app::router(state, ats_api::app::LayerConfig::default());

    let mut holder = testing::guarded_tenant_tx(&app.pool, acme.id, Duration::from_secs(10)).await;
    ats_core::repo::authorization::lock_user(&mut holder, acme.owner)
        .await
        .unwrap();

    let body = json!({ "organization_slug": SLUG, "email": OWNER_EMAIL });
    let response = common::send(
        &router,
        common::session_request("POST", "/v1/auth/password-reset", None, Some(&body)),
    )
    .await;
    assert_eq!(response.status, 202, "{}", response.text);
    assert_eq!(response.text, "");
    app.background.idle().await;
    holder.commit().await.unwrap();
    drop(guard);

    assert!(sender.sent().is_empty(), "no email is sent");
    assert!(
        testing::snapshot(&app.pool, "password_reset_tokens")
            .await
            .is_empty()
    );
    let logs = logs.contents();
    let failure = logs
        .lines()
        .find(|line| {
            line.contains("event=\"auth.password_reset.requested\"")
                && line.contains("outcome=\"database_error\"")
        })
        .unwrap_or_else(|| panic!("the timeout is logged: {logs}"));
    assert!(failure.contains("trace_id="), "{failure}");
    assert!(!logs.contains(OWNER_EMAIL), "the email address is logged");
    assert!(!logs.contains(SLUG), "the slug is logged");
}
