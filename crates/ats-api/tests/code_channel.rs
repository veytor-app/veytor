//! ATS-002 I3, the code channel status for staff (consent spec §7.13): the four lanes, the
//! ceiling, and the raise of today that adds to recovery only.

mod common;

use std::sync::Arc;

use ats_core::ai::Clock;
use ats_core::identity::RecordingCodeChannel;
use ats_core::testing;
use axum::Router;
use common::team::{Org, assert_problem, org};
use common::{AuthApp, TestResponse, call};
use serde_json::{Value, json};

struct Fixture {
    app: AuthApp,
    org: Org,
    router: Router,
}

async fn fixture() -> Fixture {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let router = app.router_with_code_channel(Arc::new(RecordingCodeChannel::new()));
    Fixture { app, org, router }
}

impl Fixture {
    async fn call(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
        token: Option<&str>,
    ) -> TestResponse {
        let token = token.unwrap_or(&self.org.owner_token);
        call(&self.router, method, uri, token, body).await
    }

    async fn get(&self) -> Value {
        let response = self
            .call("GET", "/v1/privacy/code-channel", None, None)
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    }

    /// The trail rows holding `action`, as text.
    async fn trail(&self, action: &str) -> Vec<String> {
        testing::snapshot(&self.app.pool, "audit_logs")
            .await
            .into_iter()
            .filter(|row| row.contains(action))
            .collect()
    }
}

fn lanes(status: &Value) -> Value {
    status["lanes"].clone()
}

#[tokio::test]
async fn the_status_reports_the_four_lanes_of_the_default_ceiling() {
    let f = fixture().await;
    let status = f.get().await;
    assert_eq!(status["channel_configured"], true);
    assert_eq!(status["phone_sign_in"], true);
    assert_eq!(status["phone_form"], true);
    assert_eq!(status["day"], "2026-11-30");
    assert_eq!(status["daily_ceiling"], 200);
    assert_eq!(status["today_ceiling"], 200);
    // A reserve of 20 for recovery, a quarter (50) each for confirmations and notices, and 80
    // for public sign-in.
    assert_eq!(
        lanes(&status),
        json!({
            "public": { "sent": 0, "allowance": 80 },
            "confirm": { "sent": 0, "allowance": 50 },
            "notice": { "sent": 0, "allowance": 50 },
            "recovery": { "sent": 0, "allowance": 20 },
        })
    );
}

#[tokio::test]
async fn the_ceiling_changes_within_its_range_and_is_audited() {
    let f = fixture().await;
    let changed = f
        .call(
            "PUT",
            "/v1/privacy/code-channel",
            Some(json!({ "daily_ceiling": 40 })),
            None,
        )
        .await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    let status = changed.json();
    assert_eq!(status["daily_ceiling"], 40);
    assert_eq!(status["today_ceiling"], 40);
    // The minimum ceiling keeps a public allowance of at least 10.
    assert_eq!(lanes(&status)["public"]["allowance"], 10);
    assert_eq!(lanes(&status)["recovery"]["allowance"], 10);

    let trail = f.trail("code_channel.ceiling_changed").await;
    assert_eq!(trail.len(), 1, "{trail:?}");
    assert!(trail[0].contains("\"previous\": 200"), "{}", trail[0]);
    assert!(trail[0].contains("\"ceiling\": 40"), "{}", trail[0]);
    assert!(trail[0].contains(&f.org.owner.to_string()), "{}", trail[0]);

    for bad in [
        json!({ "daily_ceiling": 39 }),
        json!({ "daily_ceiling": 10_001 }),
    ] {
        let refused = f
            .call("PUT", "/v1/privacy/code-channel", Some(bad), None)
            .await;
        assert_problem(&refused, 422, "validation-failed");
    }
    // Nothing changed on a refusal.
    assert_eq!(f.get().await["daily_ceiling"], 40);
    assert_eq!(f.trail("code_channel.ceiling_changed").await.len(), 1);
}

#[tokio::test]
async fn raising_today_adds_to_recovery_only_and_the_next_day_starts_from_the_daily_ceiling() {
    let f = fixture().await;
    let raised = f
        .call(
            "PUT",
            "/v1/privacy/code-channel/today",
            Some(json!({ "today_ceiling": 260 })),
            None,
        )
        .await;
    assert_eq!(raised.status, 200, "{}", raised.text);
    let status = raised.json();
    assert_eq!(status["today_ceiling"], 260);
    assert_eq!(lanes(&status)["recovery"]["allowance"], 80, "20 + 60");
    assert_eq!(lanes(&status)["public"]["allowance"], 80, "unchanged");
    assert_eq!(lanes(&status)["confirm"]["allowance"], 50);
    assert_eq!(lanes(&status)["notice"]["allowance"], 50);

    let trail = f.trail("code_channel.ceiling_raised_today").await;
    assert_eq!(trail.len(), 1, "{trail:?}");
    assert!(trail[0].contains("\"previous\": 200"), "{}", trail[0]);
    assert!(trail[0].contains("\"today_ceiling\": 260"), "{}", trail[0]);

    // A raise must go above today's ceiling and stay at or below 10,000.
    for bad in [
        json!({ "today_ceiling": 260 }),
        json!({ "today_ceiling": 199 }),
        json!({ "today_ceiling": 10_001 }),
    ] {
        let refused = f
            .call("PUT", "/v1/privacy/code-channel/today", Some(bad), None)
            .await;
        assert_problem(&refused, 422, "validation-failed");
    }

    // The next UTC day starts from the daily ceiling again.
    f.app
        .clock
        .advance(std::time::Duration::from_secs(24 * 60 * 60));
    // The staff session of the first day has expired; a fresh one reads the new day.
    let fresh = testing::insert_session(&f.app.pool, f.org.id, f.org.owner, f.app.clock.now())
        .await
        .cookie_value()
        .to_owned();
    let next = f
        .call("GET", "/v1/privacy/code-channel", None, Some(&fresh))
        .await;
    assert_eq!(next.status, 200, "{}", next.text);
    let next = next.json();
    assert_eq!(next["day"], "2026-12-01");
    assert_eq!(next["today_ceiling"], 200);
    assert_eq!(lanes(&next)["recovery"]["allowance"], 20);
}

/// A request with an API key instead of a session cookie.
async fn key_call(
    router: &Router,
    method: &str,
    uri: &str,
    key: &str,
    body: Option<Value>,
) -> TestResponse {
    let builder = axum::http::Request::builder()
        .method(axum::http::Method::from_bytes(method.as_bytes()).unwrap())
        .uri(uri)
        .header("origin", common::ORIGIN)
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
async fn a_key_can_read_but_not_change_the_ceiling() {
    let f = fixture().await;
    let created = call(
        &f.router,
        "POST",
        "/v1/api-keys",
        &f.org.owner_token,
        Some(json!({ "name": "ops", "grant": { "role": "admin" } })),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let key = created.json()["key"].as_str().unwrap().to_owned();
    let read = key_call(&f.router, "GET", "/v1/privacy/code-channel", &key, None).await;
    assert_eq!(read.status, 200, "{}", read.text);
    let write = key_call(
        &f.router,
        "PUT",
        "/v1/privacy/code-channel",
        &key,
        Some(json!({ "daily_ceiling": 100 })),
    )
    .await;
    assert_problem(&write, 403, "forbidden");
}
