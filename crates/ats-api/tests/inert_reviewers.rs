//! Enterprise license spec §6.5 in the Community build, which allows no module: a stored
//! `client_reviewer` membership is inert (no role, no access, nothing of the directory or the
//! roles), the team listing still shows it, and a membership change refuses only a new grant.

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::BusinessUnitId;
use ats_core::testing;
use common::AuthApp;
use serde_json::{Value, json};

fn pair(unit: BusinessUnitId, role: &str) -> Value {
    json!({ "business_unit_id": unit.to_string(), "role": role })
}

async fn external_unit(
    app: &AuthApp,
    organization: ats_core::ids::OrganizationId,
    name: &str,
) -> BusinessUnitId {
    let unit = testing::create_business_unit(&app.pool, organization, name).await;
    testing::set_business_unit_state(&app.pool, unit, false, true).await;
    unit
}

#[tokio::test]
async fn an_inert_reviewer_membership_grants_nothing_and_is_kept() {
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
    let client = external_unit(&app, organization, "Client").await;
    let other = external_unit(&app, organization, "Other client").await;
    let reviewer = testing::insert_user(
        &app.pool,
        organization,
        "reviewer@client.example",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        organization,
        reviewer,
        client,
        BusinessUnitRole::ClientReviewer,
    )
    .await;
    let token = common::session_for(&app.pool, organization, reviewer).await;

    let me = common::call(&app.router, "GET", "/v1/me", &token, None).await;
    assert_eq!(me.status, 200, "{}", me.text);
    assert_eq!(me.json()["edition"], "community");
    assert_eq!(me.json()["business_units"], json!([]));
    assert_eq!(me.json()["permissions"]["business_units"], json!({}));
    for path in ["", "/members", "/candidates", "/jobs"] {
        let uri = format!("/v1/business-units/{client}{path}");
        let response = common::call(&app.router, "GET", &uri, &token, None).await;
        assert_eq!(response.status, 404, "{uri}: {}", response.text);
    }
    for uri in ["/v1/users", "/v1/roles"] {
        let response = common::call(&app.router, "GET", uri, &token, None).await;
        assert_eq!(response.status, 403, "{uri}: {}", response.text);
    }

    let listed = common::call(&app.router, "GET", "/v1/users", &owner, None).await;
    let memberships = listed.json()["users"]
        .as_array()
        .expect("users")
        .iter()
        .find(|user| user["id"] == reviewer.to_string())
        .expect("the reviewer is listed")["memberships"]
        .clone();
    assert_eq!(memberships, json!([pair(client, "client_reviewer")]));

    // Only a grant the user does not already hold is refused, and it writes nothing.
    let uri = format!("/v1/users/{reviewer}/memberships");
    let held = json!([pair(client, "client_reviewer")]);
    let put = |body: Value| common::call(&app.router, "PUT", &uri, &owner, Some(body));
    assert_eq!(put(held.clone()).await.status, 200);
    let before = testing::snapshot(&app.pool, "business_unit_memberships").await;
    for body in [
        json!([
            pair(client, "client_reviewer"),
            pair(other, "client_reviewer")
        ]),
        json!([pair(other, "client_reviewer")]),
    ] {
        let refused = put(body).await;
        assert_eq!(refused.status, 403, "{}", refused.text);
        assert_eq!(
            refused.json()["type"],
            "urn:talvoro:problem:enterprise-feature"
        );
    }
    assert_eq!(
        testing::snapshot(&app.pool, "business_unit_memberships").await,
        before
    );
    // Changing it to another role, and removing it, are always allowed. Once it is another
    // role, changing it back is a new grant.
    assert_eq!(put(json!([pair(client, "recruiter")])).await.status, 200);
    assert_eq!(put(held).await.status, 403);
    assert_eq!(put(json!([])).await.status, 200);
}
