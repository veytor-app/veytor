//! Enterprise license spec §6.5 in the Enterprise build: without `white_label_rpo` a
//! `client_reviewer` membership is inert and no grant is made, in an organization without a
//! license, with an expired one, and with one that lacks the module. The same membership works,
//! masked, once the license is valid, and stops at `expires_at` while the server runs.
#![cfg(feature = "enterprise")]

mod common;

use std::sync::Arc;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::testing;
use serde_json::{Value, json};

use common::{ALL_MODULES, EnterpriseApp, assert_problem, license_key, now};

fn pair(unit: BusinessUnitId, role: &str) -> Value {
    json!({ "business_unit_id": unit.to_string(), "role": role })
}

/// An external-client unit with one candidate, and a member who holds only a reviewer
/// membership there, inserted as a database from a licensed server would hold it.
struct Reviewer {
    unit: BusinessUnitId,
    /// A second external-client unit, where they hold nothing.
    other: BusinessUnitId,
    user: UserId,
    session: String,
}

/// The membership as a database from a licensed server would hold it.
async fn insert_reviewer(app: &EnterpriseApp, user: UserId, unit: BusinessUnitId) {
    testing::insert_membership(
        &app.pool,
        app.organization,
        user,
        unit,
        BusinessUnitRole::ClientReviewer,
    )
    .await;
}

async fn seed(app: &EnterpriseApp) -> Reviewer {
    let unit = testing::create_business_unit(&app.pool, app.organization, "Client").await;
    testing::set_business_unit_state(&app.pool, unit, false, true).await;
    let created = app
        .send(
            "POST",
            &format!("/v1/business-units/{unit}/candidates"),
            Some(&app.owner_session),
            json!({ "full_name": "Hamish Ogilvie", "email": "hamish.o@candidates.example" }),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    app.background.idle().await;
    let (user, session) = app.user("reviewer@client.example", OrgRole::Member).await;
    insert_reviewer(app, user, unit).await;
    let other = testing::create_business_unit(&app.pool, app.organization, "Other").await;
    testing::set_business_unit_state(&app.pool, other, false, true).await;
    Reviewer {
        unit,
        other,
        user,
        session,
    }
}

async fn get(app: &EnterpriseApp, uri: &str, session: &str) -> common::Response {
    app.send("GET", uri, Some(session), Value::Null).await
}

async fn assert_inert(app: &EnterpriseApp, reviewer: &Reviewer) {
    let Reviewer {
        unit,
        other,
        user,
        session,
    } = reviewer;
    let me = get(app, "/v1/me", session).await;
    assert_eq!(me.status, 200, "{}", me.text);
    assert_eq!(me.json["business_units"], json!([]));
    for path in ["", "/members", "/candidates", "/jobs"] {
        let response = get(app, &format!("/v1/business-units/{unit}{path}"), session).await;
        assert_eq!(response.status, 404, "{path}: {}", response.text);
        assert!(!response.text.contains("Ogilvie"), "{}", response.text);
    }
    for uri in ["/v1/users", "/v1/roles"] {
        assert_eq!(get(app, uri, session).await.status, 403, "{uri}");
    }

    // The team listing keeps it, and only a new grant is refused.
    let owner = app.owner_session.as_str();
    let listed = get(app, "/v1/users", owner).await;
    let held = json!([pair(*unit, "client_reviewer")]);
    assert!(
        listed.json["users"]
            .as_array()
            .expect("users")
            .iter()
            .any(|item| item["id"] == user.to_string() && item["memberships"] == held),
        "{}",
        listed.text
    );
    let uri = format!("/v1/users/{user}/memberships");
    let resent = app.send("PUT", &uri, Some(owner), held.clone()).await;
    assert_eq!(resent.status, 200, "{}", resent.text);
    let added = json!([
        pair(*unit, "client_reviewer"),
        pair(*other, "client_reviewer")
    ]);
    let before = testing::snapshot(&app.pool, "business_unit_memberships").await;
    let refused = app.send("PUT", &uri, Some(owner), added).await;
    assert_problem(&refused, 403, "enterprise-feature");
    assert_eq!(
        testing::snapshot(&app.pool, "business_unit_memberships").await,
        before
    );
    let invited = app
        .send(
            "POST",
            "/v1/invitations",
            Some(owner),
            json!({ "email": "new@client.example", "org_role": "member", "memberships": held }),
        )
        .await;
    assert_problem(&invited, 403, "enterprise-feature");
    assert!(testing::snapshot(&app.pool, "invitations").await.is_empty());

    // Removing it, and changing it to another role, are always allowed. Once it is another
    // role, changing it back is a new grant.
    let put = |body: Value| app.send("PUT", &uri, Some(owner), body);
    let removed = put(json!([])).await;
    assert_eq!(removed.status, 200, "{}", removed.text);
    insert_reviewer(app, *user, *unit).await;
    let changed = put(json!([pair(*unit, "recruiter")])).await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    let before = testing::snapshot(&app.pool, "business_unit_memberships").await;
    assert_problem(&put(held.clone()).await, 403, "enterprise-feature");
    assert_eq!(
        testing::snapshot(&app.pool, "business_unit_memberships").await,
        before
    );
    // Put back what the next license state starts from.
    assert_eq!(put(json!([])).await.status, 200);
    insert_reviewer(app, *user, *unit).await;
}

#[tokio::test]
async fn a_reviewer_is_inert_without_the_module_and_works_once_it_is_licensed() {
    let mut app = EnterpriseApp::new().await;
    let reviewer = seed(&app).await;
    let organization = app.organization;
    let without_module: Vec<&str> = ALL_MODULES
        .into_iter()
        .filter(|module| *module != "white_label_rpo")
        .collect();
    for keys in [
        license_key(OrganizationId::new(), &ALL_MODULES, "2099-01-01T00:00:00Z"),
        license_key(organization, &ALL_MODULES, "2026-06-01T00:00:00Z"),
        license_key(organization, &without_module, "2099-01-01T00:00:00Z"),
    ] {
        app.license(&keys);
        assert_inert(&app, &reviewer).await;
    }

    app.license(&license_key(
        organization,
        &ALL_MODULES,
        "2099-01-01T00:00:00Z",
    ));
    let list = format!("/v1/business-units/{}/candidates", reviewer.unit);
    let listed = get(&app, &list, &reviewer.session).await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    assert_eq!(listed.json["items"][0]["full_name"], "Hamish O.");
    assert!(!listed.text.contains("hamish.o@"), "{}", listed.text);
}

async fn public_edition(app: &EnterpriseApp) -> Value {
    app.send("GET", "/v1/edition", None, Value::Null).await.json["edition"].clone()
}

/// One process, no restart: Enterprise behaviour one second before `expires_at`, Community
/// behaviour at it.
#[tokio::test]
async fn the_license_expires_while_the_server_runs() {
    let mut app = EnterpriseApp::new().await;
    let expires_at = now() + jiff::SignedDuration::from_hours(1);
    app.license(&license_key(
        app.organization,
        &ALL_MODULES,
        &expires_at.to_string(),
    ));
    let reviewer = seed(&app).await;
    let unit = format!("/v1/business-units/{}", reviewer.unit);
    app.clock
        .advance(std::time::Duration::from_secs(60 * 60 - 1));
    assert_eq!(get(&app, &unit, &reviewer.session).await.status, 200);
    let me = get(&app, "/v1/me", &reviewer.session).await;
    assert_eq!(me.json["edition"], "enterprise");
    assert_eq!(public_edition(&app).await, "enterprise");

    app.clock.advance(std::time::Duration::from_secs(1));
    assert_eq!(get(&app, &unit, &reviewer.session).await.status, 404);
    let me = get(&app, "/v1/me", &reviewer.session).await;
    assert_eq!(me.json["edition"], "community");
    assert_eq!(me.json["enterprise_modules"], json!([]));
    assert_eq!(public_edition(&app).await, "community");
}

/// Moves the clock past `expires_at` while the invitee's password is hashed.
#[derive(Debug)]
struct ExpiresWhileHashing {
    clock: Arc<ats_core::ai::ManualClock>,
    inner: ats_core::auth::password::Argon2Passwords,
}

impl ats_core::auth::password::PasswordHasher for ExpiresWhileHashing {
    fn hash(&self, password: &str) -> Result<String, ats_core::auth::password::HashingFailed> {
        self.clock.advance(std::time::Duration::from_secs(2));
        self.inner.hash(password)
    }

    fn verify(
        &self,
        password: &str,
        stored: Option<&str>,
    ) -> ats_core::auth::password::Verification {
        self.inner.verify(password, stored)
    }
}

async fn invite(
    app: &EnterpriseApp,
    unit: BusinessUnitId,
    email: &str,
) -> ats_core::auth::link_token::LinkToken {
    let (_, token) = testing::insert_invitation(
        &app.pool,
        app.organization,
        app.owner,
        email,
        OrgRole::Member,
        &[(unit, BusinessUnitRole::ClientReviewer)],
        now(),
    )
    .await;
    token
}

async fn accept(app: &EnterpriseApp, token: &str) -> common::Response {
    app.send(
        "POST",
        "/v1/invitations/accept",
        None,
        json!({ "token": token, "display_name": "Client", "password": "client long password" }),
    )
    .await
}

/// ADR 0003 §5, A3: the acceptance reads the license once, so the grant it commits and the `Me`
/// it returns agree, and the next request sees the expiry. A4: an outstanding invitation
/// accepted after expiry creates nothing and stays valid.
#[tokio::test]
async fn an_acceptance_sees_one_license_state() {
    let mut app = EnterpriseApp::new().await;
    let unit = testing::create_business_unit(&app.pool, app.organization, "Client").await;
    testing::set_business_unit_state(&app.pool, unit, false, true).await;
    let expires_at = now() + jiff::SignedDuration::from_secs(1);
    app.set_password_hasher(Arc::new(ExpiresWhileHashing {
        clock: app.clock.clone(),
        inner: Default::default(),
    }));
    app.license(&license_key(
        app.organization,
        &ALL_MODULES,
        &expires_at.to_string(),
    ));
    let first = invite(&app, unit, "first@client.example").await;
    let second = invite(&app, unit, "second@client.example").await;
    let accepted = accept(&app, first.expose()).await;
    assert_eq!(accepted.status, 200, "{}", accepted.text);
    assert_eq!(accepted.json["edition"], "enterprise");
    assert_eq!(
        accepted.json["business_units"][0]["role"],
        "client_reviewer"
    );

    let users = testing::snapshot(&app.pool, "users").await;
    let sessions = testing::snapshot(&app.pool, "sessions").await;
    let invitations = testing::snapshot(&app.pool, "invitations").await;
    let refused = accept(&app, second.expose()).await;
    assert_problem(&refused, 403, "enterprise-feature");
    assert_eq!(testing::snapshot(&app.pool, "users").await, users);
    assert_eq!(testing::snapshot(&app.pool, "sessions").await, sessions);
    assert_eq!(
        testing::snapshot(&app.pool, "invitations").await,
        invitations
    );
}
