//! `GET /v1/license` in the Community build (enterprise license spec §7.2).

mod common;

use ats_core::auth::OrgRole;
use ats_core::testing;
use common::AuthApp;
use serde_json::json;

#[tokio::test]
async fn the_community_build_answers_community_build() {
    let app = AuthApp::new().await;
    let (organization, _) = testing::create_organization(&app.pool, "acme").await;
    let owner = testing::insert_user(
        &app.pool,
        organization,
        "owner@example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    let owner = common::session_for(&app.pool, organization, owner).await;

    let response = common::call(&app.router, "GET", "/v1/license", &owner, None).await;

    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(
        response.json(),
        json!({
            "build": "community",
            "edition": "community",
            "state": "community_build",
            "license": null,
            "active_modules": [],
            "seats_used": 1,
            "over_seat_limit": false,
            "rejected_keys": [],
        })
    );
}
