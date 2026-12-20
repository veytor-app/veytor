//! ATS-001 S10 AC 2, spec §9.1 in the Enterprise build: `client_reviewer` is invited, assigned,
//! and granted at acceptance in an external-client unit, and refused with `422` in any other
//! unit. Invitation, assignment, and acceptance all apply the one rule,
//! `BusinessUnitRole::grantable_in`. (The Community build refuses the role with
//! `403 enterprise-feature`: `crates/ats-api/tests/invitations.rs`.)
#![cfg(feature = "enterprise")]

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::testing;
use serde_json::{Value, json};

use common::{EnterpriseApp, assert_problem, error_codes, now};

fn reviewer_in(unit: impl std::fmt::Display) -> Value {
    json!([{ "business_unit_id": unit.to_string(), "role": "client_reviewer" }])
}

#[tokio::test]
async fn client_reviewers_are_invited_and_assigned_only_in_external_client_units() {
    let app = EnterpriseApp::new().await;
    let owner = Some(app.owner_session.as_str());
    let client = testing::create_business_unit(&app.pool, app.organization, "Client").await;
    testing::set_business_unit_state(&app.pool, client, false, true).await;
    let internal = app.unit;

    // In a unit that is not an external client: `422`, and nothing is stored.
    let refused = app
        .send(
            "POST",
            "/v1/invitations",
            owner,
            json!({ "email": "c1@example.com", "org_role": "member", "memberships": reviewer_in(internal) }),
        )
        .await;
    assert_problem(&refused, 422, "validation-failed");
    assert_eq!(
        error_codes(&refused),
        ["memberships.client_reviewer_not_external"]
    );
    assert!(testing::snapshot(&app.pool, "invitations").await.is_empty());

    // In an external-client unit: invited.
    let invited = app
        .send(
            "POST",
            "/v1/invitations",
            owner,
            json!({ "email": "c1@example.com", "org_role": "member", "memberships": reviewer_in(client) }),
        )
        .await;
    assert_eq!(invited.status, 201, "{}", invited.text);
    assert_eq!(invited.json["memberships"], reviewer_in(client));

    // Assigning an existing member: refused in the internal unit, granted in the client's.
    let (member, _) = app.user("member@example.com", OrgRole::Member).await;
    let uri = format!("/v1/users/{member}/memberships");
    let refused = app.send("PUT", &uri, owner, reviewer_in(internal)).await;
    assert_problem(&refused, 422, "validation-failed");
    assert_eq!(
        error_codes(&refused),
        ["memberships.client_reviewer_not_external"]
    );
    assert!(
        testing::snapshot(&app.pool, "business_unit_memberships")
            .await
            .is_empty()
    );
    let assigned = app.send("PUT", &uri, owner, reviewer_in(client)).await;
    assert_eq!(assigned.status, 200, "{}", assigned.text);
    assert_eq!(assigned.json["memberships"], reviewer_in(client));
    app.pool.close().await;
}

#[tokio::test]
async fn acceptance_grants_client_reviewer_only_in_a_unit_that_is_still_an_external_client() {
    let app = EnterpriseApp::new().await;
    let client = testing::create_business_unit(&app.pool, app.organization, "Client").await;
    let former = testing::create_business_unit(&app.pool, app.organization, "Former").await;
    testing::set_business_unit_state(&app.pool, client, false, true).await;
    // An invitation that names both units, sent while both were external clients; one has
    // stopped being one since.
    let (_, token) = testing::insert_invitation(
        &app.pool,
        app.organization,
        app.owner,
        "client@example.com",
        OrgRole::Member,
        &[
            (client, BusinessUnitRole::ClientReviewer),
            (former, BusinessUnitRole::ClientReviewer),
        ],
        now(),
    )
    .await;

    let accepted = app
        .send(
            "POST",
            "/v1/invitations/accept",
            None,
            json!({
                "token": token.expose(),
                "display_name": "Client Reviewer",
                "password": "client long password",
            }),
        )
        .await;

    assert_eq!(accepted.status, 200, "{}", accepted.text);
    assert_eq!(accepted.json["edition"], "enterprise");
    let roles: Vec<(String, Value)> = accepted.json["business_units"]
        .as_array()
        .unwrap()
        .iter()
        .map(|unit| {
            (
                unit["id"].as_str().unwrap().to_owned(),
                unit["role"].clone(),
            )
        })
        .collect();
    assert_eq!(
        roles,
        [(client.to_string(), json!("client_reviewer"))],
        "{}",
        accepted.text
    );
    let memberships = testing::snapshot(&app.pool, "business_unit_memberships").await;
    assert_eq!(memberships.len(), 1, "{memberships:?}");
    assert!(memberships[0].contains(&client.to_string()));
    app.pool.close().await;
}

/// ADR 0003 A4: a reviewer-only invitation whose only grant went stale (its unit archived, or no
/// longer an external client) is refused at acceptance. It creates no user and no session, so no
/// member with an empty membership map ever holds the `member` row (`users.read`), and
/// `GET /v1/users` stays closed. The invitation stays valid.
#[tokio::test]
async fn a_reviewer_invitation_that_lost_its_only_grant_is_refused_at_acceptance() {
    for archive in [true, false] {
        let app = EnterpriseApp::new().await;
        let client = testing::create_business_unit(&app.pool, app.organization, "Client").await;
        testing::set_business_unit_state(&app.pool, client, false, true).await;
        let (_, token) = testing::insert_invitation(
            &app.pool,
            app.organization,
            app.owner,
            "stale@example.com",
            OrgRole::Member,
            &[(client, BusinessUnitRole::ClientReviewer)],
            now(),
        )
        .await;
        // The unit is archived, or stops being an external client, before acceptance.
        if archive {
            testing::set_business_unit_state(&app.pool, client, true, true).await;
        } else {
            testing::set_business_unit_state(&app.pool, client, false, false).await;
        }
        let users = testing::snapshot(&app.pool, "users").await;
        let sessions = testing::snapshot(&app.pool, "sessions").await;
        let invitations = testing::snapshot(&app.pool, "invitations").await;

        let body = json!({
            "token": token.expose(),
            "display_name": "Stale Reviewer",
            "password": "stale long password",
        });
        let refused = app
            .send("POST", "/v1/invitations/accept", None, body.clone())
            .await;
        let session = refused
            .headers
            .get_all("set-cookie")
            .iter()
            .find_map(|value| {
                value
                    .to_str()
                    .unwrap()
                    .split(';')
                    .next()?
                    .strip_prefix("__Host-talvoro_session=")
            });
        let directory = app.send("GET", "/v1/users", session, Value::Null).await;
        assert_problem(&directory, 401, "unauthenticated");
        assert_problem(&refused, 422, "validation-failed");
        assert_eq!(error_codes(&refused), ["memberships.archived_unit"]);
        assert!(refused.headers.get("set-cookie").is_none());
        assert_eq!(testing::snapshot(&app.pool, "users").await, users);
        assert_eq!(testing::snapshot(&app.pool, "sessions").await, sessions);
        assert_eq!(
            testing::snapshot(&app.pool, "invitations").await,
            invitations,
            "the invitation stays valid"
        );
        app.pool.close().await;
    }
}
