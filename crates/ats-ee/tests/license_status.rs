//! `GET /v1/license` and `Me.enterprise_modules` in the Enterprise composition, and the real
//! `veytor-ee` refusing the test key (enterprise license spec §6.1, §7.2, §7.3).
#![cfg(feature = "enterprise")]

mod common;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::Arc;

use ats_core::auth::OrgRole;
use ats_core::ids::OrganizationId;
use ats_core::testing::{self, TestDatabase};
use ats_ee::license::PublicKey;
use ats_ee::license::gate::EnterpriseLicenseGate;
use ats_ee::license::issue::{public_key_from_text, sign};
use common::{EnterpriseApp, assert_problem, now};
use serde_json::{Value, json};

const PRIVATE: &[u8] = include_bytes!("fixtures/test-license-private-key.pk8");
const PUBLIC: &str = include_str!("fixtures/test-license-key.pub");

fn test_key(organization: OrganizationId, max_seats: u32, expires_at: &str) -> String {
    let payload = json!({
        "license_id": "0199c0de-0000-7000-8000-00000000a001",
        "licensee": "Acme GmbH",
        "org_id": organization.as_uuid(),
        "tier": "enterprise",
        "max_seats": max_seats,
        "enabled_modules": ["white_label_rpo", "sso_saml", "future_module"],
        "issued_at": "2026-01-01T00:00:00Z",
        "expires_at": expires_at,
    });
    sign(payload.to_string().as_bytes(), PRIVATE).expect("signs")
}

/// Composes the test-trusting gate over `keys`, as `veytor-ee-test` does.
fn license(app: &mut EnterpriseApp, keys: &str) {
    let trusted = [PublicKey::test(
        public_key_from_text(PUBLIC).expect("the test public key"),
    )];
    let mut extensions = ats_ee::extensions(&trusted).expect("the Enterprise extensions");
    extensions.license = Arc::new(EnterpriseLicenseGate::new(keys, &trusted));
    app.set_extensions(extensions);
}

#[tokio::test]
async fn the_status_follows_the_license_and_the_clock() {
    let mut app = EnterpriseApp::new().await;
    let (_, admin) = app.user("admin@example.com", OrgRole::Admin).await;
    let (_, member) = app.user("member@example.com", OrgRole::Member).await;
    let key = test_key(app.organization, 2, "2026-12-20T00:00:00Z");
    license(&mut app, &format!("{key},junk"));

    let response = app
        .send("GET", "/v1/license", Some(&admin), Value::Null)
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.headers["cache-control"], "no-store");
    assert_eq!(
        response.json,
        json!({
            "build": "enterprise",
            "edition": "enterprise",
            "state": "valid",
            "license": {
                "license_id": "0199c0de-0000-7000-8000-00000000a001",
                "licensee": "Acme GmbH",
                "tier": "enterprise",
                "max_seats": 2,
                "issued_at": "2026-01-01T00:00:00Z",
                "expires_at": "2026-12-20T00:00:00Z",
                "enabled_modules": ["sso_saml", "white_label_rpo"],
                "unsupported_modules": ["future_module"],
                "expires_soon": true,
                "test_license": true,
            },
            "active_modules": ["sso_saml", "white_label_rpo"],
            "seats_used": 3,
            "over_seat_limit": true,
            "rejected_keys": [{"position": 2, "reason": "malformed"}],
        })
    );
    assert!(!response.text.contains("vtylic1"), "no key in a response");
    let me = app.send("GET", "/v1/me", Some(&admin), Value::Null).await;
    assert_eq!(
        me.json["enterprise_modules"],
        json!(["sso_saml", "white_label_rpo"])
    );
    let refused = app
        .send("GET", "/v1/license", Some(&member), Value::Null)
        .await;
    assert_problem(&refused, 403, "forbidden");
    let anonymous = app.send("GET", "/v1/license", None, Value::Null).await;
    assert_problem(&anonymous, 401, "unauthenticated");

    // The license expires while the server runs.
    app.clock.advance(
        "2026-12-20T00:00:00Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .duration_since(now())
            .unsigned_abs(),
    );
    let session = testing::insert_session(
        &app.pool,
        app.organization,
        app.owner,
        "2026-12-20T00:00:00Z".parse().unwrap(),
    )
    .await;
    let response = app
        .send(
            "GET",
            "/v1/license",
            Some(session.cookie_value()),
            Value::Null,
        )
        .await;
    assert_eq!(response.json["state"], "expired", "{}", response.text);
    assert_eq!(response.json["edition"], "community");
    assert_eq!(response.json["active_modules"], json!([]));
    assert_eq!(response.json["license"]["expires_soon"], false);
}

#[tokio::test]
async fn an_organization_without_a_license_is_absent() {
    let mut app = EnterpriseApp::new().await;
    let key = test_key(OrganizationId::new(), 5, "2099-01-01T00:00:00Z");
    license(&mut app, &key);
    let owner = app.owner_session.clone();
    let response = app
        .send("GET", "/v1/license", Some(&owner), Value::Null)
        .await;
    assert_eq!(response.json["state"], "absent", "{}", response.text);
    assert_eq!(response.json["license"], Value::Null);
    assert_eq!(response.json["over_seat_limit"], false);
    assert_eq!(response.json["rejected_keys"], json!([]));
}

/// Spec §6.1: the shipped binary never trusts the test key. This runs the real `veytor-ee`, so
/// an entry point wired to the test key fails here.
#[tokio::test]
async fn the_shipped_binary_rejects_a_test_signed_key() {
    let database = TestDatabase::create().await;
    let pool = ats_core::db::connect(&database.settings()).await.unwrap();
    ats_core::db::migrate(&pool).await.unwrap();
    let (organization, _) = testing::create_organization(&pool, "acme").await;
    let owner = testing::insert_user(
        &pool,
        organization,
        "owner@example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    let session = testing::insert_session(&pool, organization, owner, jiff::Timestamp::now()).await;

    let mut server = Command::new(env!("CARGO_BIN_EXE_veytor-ee"))
        .env_clear()
        .env("DATABASE_URL", database.url())
        .env("VEYTOR_LISTEN_ADDR", "127.0.0.1:0")
        .env("PUBLIC_ORIGIN", common::ORIGIN)
        .env(
            "PIPELINE_CURSOR_KEY",
            "ERERERERERERERERERERERERERERERERERERERERERE",
        )
        .env(
            "SPAM_NETWORK_KEY",
            "dmV5dG9yLXRlc3Qtc3BhbS1uZXR3b3JrLWtleS0zMmI=",
        )
        .env(
            "SCHEDULING_LINK_KEY",
            "REREREREREREREREREREREREREREREREREREREREREQ",
        )
        .env(
            "OFFER_LINK_KEY",
            "IiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiI",
        )
        .env(
            "TALENT_SEARCH_CURSOR_KEY",
            "MzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzM",
        )
        .env(
            "IDENTITY_DIGEST_KEY",
            "dGFsdm9yby10ZXN0LWlkZW50aXR5LWRpZ2VzdC1rZXk=",
        )
        .env(
            "VEYTOR_LICENSE_KEY",
            test_key(organization, 5, "2099-01-01T00:00:00Z"),
        )
        .env("NO_COLOR", "1")
        .stderr(Stdio::piped())
        .spawn()
        .expect("run veytor-ee serve");
    let mut lines = BufReader::new(server.stderr.take().unwrap()).lines();
    let address = lines
        .by_ref()
        .map_while(Result::ok)
        .find_map(|line| {
            let rest = line
                .contains("serving")
                .then(|| line.split_once("addr="))??
                .1;
            rest.split_whitespace().next().map(str::to_owned)
        })
        .expect("the server says where it serves");
    // Drains the log, so the server never blocks on a full pipe.
    std::thread::spawn(move || lines.map_while(Result::ok).count());

    let response = reqwest::Client::new()
        .get(format!("http://{address}/v1/license"))
        .header(
            "cookie",
            format!("__Host-veytor_session={}", session.cookie_value()),
        )
        .send()
        .await;
    let body = match response {
        Ok(response) => response.text().await,
        Err(error) => Err(error),
    };
    server.kill().ok();
    server.wait().ok();
    let body: Value = serde_json::from_str(&body.expect("a response")).expect("JSON");
    assert_eq!(body["state"], "absent", "{body}");
    assert_eq!(
        body["rejected_keys"],
        json!([{"position": 1, "reason": "bad_signature"}])
    );
}
