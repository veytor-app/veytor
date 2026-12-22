//! Requests to `/mcp` and the MCP key routes.

use axum::body::Body;
use axum::http::{Method, Request};
use serde_json::{Value, json};

use super::{AuthApp, ORIGIN, PEER, TestResponse, call, from_peer, send};

/// The password every fixture user signs with.
pub const PASSWORD: &str = "correct horse battery staple";

/// A `POST /mcp` with the given headers and raw body.
pub fn request(headers: &[(&str, &str)], body: impl Into<Body>) -> Request<Body> {
    let mut builder = Request::builder().method(Method::POST).uri("/mcp");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    from_peer(builder.body(body.into()).unwrap(), PEER)
}

pub fn message(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
}

/// Sends `body` with an MCP (or any) Bearer key, as an agent does: no `Origin`, no cookie.
pub async fn with_key(app: &AuthApp, key: &str, body: &Value) -> TestResponse {
    let bearer = format!("Bearer {key}");
    send(
        &app.router,
        request(
            &[
                ("authorization", &bearer),
                ("content-type", "application/json"),
            ],
            body.to_string(),
        ),
    )
    .await
}

/// Sends `body` with a session cookie and the public `Origin`, as the playground does.
pub async fn with_session(app: &AuthApp, token: &str, body: &Value) -> TestResponse {
    let cookie = format!("__Host-talvoro_session={token}");
    send(
        &app.router,
        request(
            &[
                ("cookie", &cookie),
                ("origin", ORIGIN),
                ("content-type", "application/json"),
            ],
            body.to_string(),
        ),
    )
    .await
}

/// The `tools/call` result of a `200`.
pub async fn tool(app: &AuthApp, key: &str, name: &str, arguments: Value) -> Value {
    let body = message(
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    );
    let response = with_key(app, key, &body).await;
    assert_eq!(response.status, 200, "{}", response.text);
    response.json()["result"].clone()
}

/// An RFC 3339 expiry `days` after the test clock's now.
pub fn in_days(app: &AuthApp, days: i64) -> String {
    let now = ats_core::ai::Clock::now(app.clock.as_ref());
    (now + jiff::SignedDuration::from_hours(24 * days)).to_string()
}

pub async fn create_key(app: &AuthApp, session: &str, name: &str) -> TestResponse {
    let body = json!({
        "name": name,
        "expires_at": in_days(app, 30),
        "current_password": PASSWORD,
    });
    call(&app.router, "POST", "/v1/me/mcp-keys", session, Some(body)).await
}

/// A new key's ID and full key.
pub async fn new_key(app: &AuthApp, session: &str) -> (String, String) {
    let response = create_key(app, session, "agent").await;
    assert_eq!(response.status, 201, "{}", response.text);
    let json = response.json();
    (
        json["id"].as_str().unwrap().to_owned(),
        json["key"].as_str().unwrap().to_owned(),
    )
}
