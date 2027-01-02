//! The Enterprise binary `veytor-ee` (ADR 0003 §5, Board decision 2b): the same commands and
//! the same single OpenAPI contract as `ats-api`, with the Enterprise edition in `Me`.
#![cfg(feature = "enterprise")]

mod common;

use std::process::Command;
use std::sync::Arc;

use ats_api::app::{AppState, AuthConfig, LayerConfig, router};
use ats_core::auth::bootstrap::{BootstrapInput, bootstrap};
use ats_core::auth::password::Argon2Passwords;
use ats_core::secret::Secret;
use ats_core::testing::TestDatabase;
use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use tower::ServiceExt;

const ORIGIN: &str = "https://ats.veytor.test";

#[test]
fn the_enterprise_binary_serves_the_one_openapi_document() {
    let output = Command::new(env!("CARGO_BIN_EXE_veytor-ee"))
        .env_clear()
        .arg("openapi")
        .output()
        .expect("run veytor-ee openapi");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        ats_api::openapi::to_json()
    );
}

#[test]
fn the_enterprise_binary_has_the_same_commands() {
    let output = Command::new(env!("CARGO_BIN_EXE_veytor-ee"))
        .env_clear()
        .arg("no-such-command")
        .output()
        .expect("run veytor-ee");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("usage: veytor-ee [serve | migrate | talent-index-executor | revoke-outreach-key <key-id> | openapi | mcp-tools | bootstrap"),
        "{stderr}"
    );
}

/// `Me.edition` is the effective edition (spec §6.4): the Enterprise binary alone does not make
/// an organization Enterprise, a valid license does.
#[tokio::test]
async fn me_reports_the_enterprise_edition_only_under_a_valid_license() {
    let test_db = TestDatabase::create().await;
    let pool = ats_core::db::connect(&test_db.settings()).await.unwrap();
    ats_core::db::migrate(&pool).await.unwrap();
    let password = "enterprise long password";
    let organization = bootstrap(
        &pool,
        Arc::new(Argon2Passwords::new()),
        BootstrapInput {
            org_slug: "acme".to_owned(),
            org_name: "Acme".to_owned(),
            country: "DE".to_owned(),
            owner_email: "ana@example.com".to_owned(),
            owner_name: "Ana".to_owned(),
            password: Secret::new(password.to_owned()),
        },
        "2026-11-30T10:00:00Z".parse().unwrap(),
    )
    .await
    .unwrap()
    .organization_id;

    let unlicensed = ats_ee::extensions(&ats_ee::license::keys::production())
        .expect("the Enterprise extensions are configured");
    assert_eq!(
        edition_in_me(&pool, unlicensed, password).await,
        "community"
    );
    let license = common::license_key(organization, &[], "2099-01-01T00:00:00Z");
    let licensed = common::licensed_extensions(&license);
    assert_eq!(edition_in_me(&pool, licensed, password).await, "enterprise");
    pool.close().await;
}

/// Signs the owner in to a server with `extensions` and returns `Me.edition`.
async fn edition_in_me(
    pool: &sqlx::PgPool,
    extensions: ats_core::extensions::Extensions,
    password: &str,
) -> serde_json::Value {
    let state = AppState::new(pool.clone(), ats_core::testing::digest_keys())
        .with_extensions(extensions)
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            ..AuthConfig::default()
        });
    let app = router(state, LayerConfig::default());

    let body = serde_json::json!({
        "organization_slug": "acme", "email": "ana@example.com", "password": password,
    });
    let response = app
        .oneshot(
            Request::post("/v1/auth/sessions")
                .header("origin", ORIGIN)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let me: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    me["edition"].clone()
}
