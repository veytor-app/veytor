//! ATS-002 S10 through the API in the Community build (spec §7.9, ADR 0004 §8): the route is
//! documented, validates its body, checks its permissions, and refuses with
//! `403 enterprise-feature`; it never counts a run toward the verification limit, never writes,
//! and an API key never passes `privacy.manage`.
//!
//! The packs themselves are tested in `ats-core` (the data) and `ats-ee` (the documents).

mod common;

use ats_core::auth::OrgRole;
use common::AuthApp;
use common::team::org;
use serde_json::{Value, json};

const EXPORTS: &str = "/v1/compliance-exports";

fn body(pack: &str) -> Value {
    json!({
        "pack": pack,
        "from": "2026-01-01T00:00:00Z",
        "to": "2026-02-01T00:00:00Z",
    })
}

async fn post(app: &AuthApp, token: &str, body: Value) -> common::TestResponse {
    common::call(&app.router, "POST", EXPORTS, token, Some(body)).await
}

#[tokio::test]
async fn the_community_build_refuses_both_packs_with_enterprise_feature() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    for pack in ["dpo", "eu_ai_act"] {
        let response = post(&app, &acme.owner_token, body(pack)).await;
        assert_eq!(response.status, 403, "{pack}: {}", response.text);
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:enterprise-feature"
        );
    }
    // A business unit filter changes nothing: the build refuses before it reads.
    let mut filtered = body("dpo");
    filtered["business_unit_id"] = json!(acme.unit);
    assert_eq!(post(&app, &acme.owner_token, filtered).await.status, 403);
}

#[tokio::test]
async fn an_unknown_pack_and_a_bad_period_are_422_in_every_edition() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    for pack in ["fcra", "FCRA", "dpo ", "", "nope"] {
        let response = post(&app, &acme.owner_token, body(pack)).await;
        assert_eq!(response.status, 422, "{pack:?}: {}", response.text);
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:validation-failed"
        );
        assert_eq!(response.json()["errors"][0]["pointer"], "/pack");
    }
    let bad_periods = [
        (json!("yesterday"), json!("2026-02-01T00:00:00Z"), "/from"),
        (json!("2026-01-01T00:00:00Z"), json!(""), "/to"),
        (
            json!("2026-02-01T00:00:00Z"),
            json!("2026-02-01T00:00:00Z"),
            "/to",
        ),
        (
            json!("2026-02-02T00:00:00Z"),
            json!("2026-02-01T00:00:00Z"),
            "/to",
        ),
        (
            json!("2024-01-01T00:00:00Z"),
            json!("2026-02-01T00:00:00Z"),
            "/to",
        ),
    ];
    for (from, to, pointer) in bad_periods {
        let response = post(
            &app,
            &acme.owner_token,
            json!({ "pack": "dpo", "from": from, "to": to }),
        )
        .await;
        assert_eq!(response.status, 422, "{from} {to}: {}", response.text);
        assert_eq!(response.json()["errors"][0]["pointer"], pointer);
    }
    // A period of exactly 366 days is allowed (then the Community build refuses it).
    let response = post(
        &app,
        &acme.owner_token,
        json!({ "pack": "dpo", "from": "2026-01-01T00:00:00Z", "to": "2027-01-02T00:00:00Z" }),
    )
    .await;
    assert_eq!(response.status, 403, "{}", response.text);
    // A body without a period is invalid as a whole.
    let response = post(&app, &acme.owner_token, json!({ "pack": "dpo" })).await;
    assert_eq!(response.status, 422, "{}", response.text);
    assert_eq!(response.json()["errors"][0]["pointer"], "");
}

#[tokio::test]
async fn the_permission_follows_the_pack() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let member = ats_core::testing::insert_user(
        &app.pool,
        acme.id,
        "member@acme.test",
        OrgRole::Member,
        None,
    )
    .await;
    let member_token = common::session_for(&app.pool, acme.id, member).await;
    // Without `privacy.read` neither pack is allowed, and an unknown pack is not looked at.
    for pack in ["dpo", "eu_ai_act", "fcra"] {
        let response = post(&app, &member_token, body(pack)).await;
        assert_eq!(response.status, 403, "{pack}: {}", response.text);
        assert_eq!(response.json()["type"], "urn:talvoro:problem:forbidden");
    }
    // Unauthenticated: 401.
    let response = common::send(
        &app.router,
        common::session_request("POST", EXPORTS, None, Some(&body("dpo"))),
    )
    .await;
    assert_eq!(response.status, 401, "{}", response.text);
}

#[tokio::test]
async fn the_community_build_counts_nothing_and_records_nothing() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    for _ in 0..8 {
        assert_eq!(
            post(&app, &acme.owner_token, body("eu_ai_act"))
                .await
                .status,
            403
        );
    }
    // No run was counted: the verification limit is untouched.
    for _ in 0..5 {
        let response = common::call(
            &app.router,
            "POST",
            "/v1/ai-audit-logs/verify",
            &acme.owner_token,
            None,
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.text);
    }
    let rows = ats_core::testing::snapshot(&app.pool, "audit_logs").await;
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains("ai_audit.chain_verified"))
            .count(),
        5
    );
}

#[test]
fn the_route_is_in_the_document_for_both_builds() {
    let doc: Value = serde_json::from_str(&ats_api::openapi::to_json()).unwrap();
    let operation = &doc["paths"][EXPORTS]["post"];
    assert_eq!(operation["operationId"], "createComplianceExport");
    for status in ["200", "401", "403", "404", "422", "429"] {
        assert!(operation["responses"][status].is_object(), "{status}");
    }
    assert!(operation["responses"]["429"]["headers"]["Retry-After"].is_object());
    let description = operation["description"].as_str().unwrap();
    assert!(description.contains("comparison only"), "{description}");
    assert!(description.contains("5"), "{description}");
}
