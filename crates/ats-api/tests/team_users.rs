//! ATS-001 S6, users and memberships (spec §7.5) on a real PostgreSQL 17 database as a role that
//! cannot bypass row-level security:
//!
//! - AC 1: listing, changing roles and names, replacing memberships, deactivating and
//!   reactivating, with the owner-only operations, the last-owner and self-deactivation `409`s,
//!   and the membership `422`s;
//! - AC 3: deactivation ends the user's sessions before the response: their next request is
//!   `401`.

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::password::{Argon2Passwords, PasswordHasher};
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{OrganizationId, UserId};
use ats_core::testing;
use serde_json::{Value, json};

use common::AuthApp;
use common::team::{Org, assert_problem, error_codes, org};

const PASSWORD: &str = "member password long";

struct Team {
    app: AuthApp,
    acme: Org,
    second_unit: ats_core::ids::BusinessUnitId,
    admin: UserId,
    admin_token: String,
    recruiter: UserId,
    recruiter_token: String,
    /// A member with memberships in both units.
    member: UserId,
}

async fn user(app: &AuthApp, org: OrganizationId, email: &str, role: OrgRole) -> UserId {
    let hash = Argon2Passwords::new().hash(PASSWORD).unwrap();
    testing::insert_user(&app.pool, org, email, role, Some(&hash)).await
}

async fn team() -> Team {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let second_unit = testing::create_business_unit(&app.pool, acme.id, "Second").await;
    let admin = user(&app, acme.id, "admin@example.com", OrgRole::Admin).await;
    let recruiter = user(&app, acme.id, "rec@example.com", OrgRole::Member).await;
    testing::insert_membership(
        &app.pool,
        acme.id,
        recruiter,
        acme.unit,
        BusinessUnitRole::Recruiter,
    )
    .await;
    let member = user(&app, acme.id, "member@example.com", OrgRole::Member).await;
    testing::insert_membership(
        &app.pool,
        acme.id,
        member,
        acme.unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        acme.id,
        member,
        second_unit,
        BusinessUnitRole::HiringManager,
    )
    .await;
    let admin_token = common::session_for(&app.pool, acme.id, admin).await;
    let recruiter_token = common::session_for(&app.pool, acme.id, recruiter).await;
    Team {
        app,
        acme,
        second_unit,
        admin,
        admin_token,
        recruiter,
        recruiter_token,
        member,
    }
}

impl Team {
    async fn call(
        &self,
        method: &str,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> common::TestResponse {
        common::call(&self.app.router, method, uri, token, body).await
    }

    async fn list(&self, token: &str, query: &str) -> Vec<Value> {
        let response = self
            .call("GET", &format!("/v1/users{query}"), token, None)
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()["users"].as_array().unwrap().clone()
    }
}

fn find(users: &[Value], id: UserId) -> &Value {
    users
        .iter()
        .find(|user| user["id"] == id.to_string())
        .unwrap_or_else(|| panic!("{id} in {users:?}"))
}

/// `GET /v1/users`: every user of the organization with role, status, and memberships; members
/// see memberships only in the units they can read; nothing of another organization.
#[tokio::test]
async fn the_user_list_shows_roles_statuses_and_visible_memberships() {
    let t = team().await;
    let other = org(&t.app, "other").await;
    let users = t.list(&t.acme.owner_token, "").await;
    assert_eq!(users.len(), 4, "{users:?}");
    assert!(!format!("{users:?}").contains(&other.owner.to_string()));
    let member = find(&users, t.member);
    assert_eq!(member["email"], "member@example.com");
    assert_eq!(member["org_role"], "member");
    assert_eq!(member["status"], "active");
    assert_eq!(member["memberships"].as_array().unwrap().len(), 2);
    assert_eq!(find(&users, t.acme.owner)["memberships"], json!([]));

    // The recruiter reads the directory, but sees memberships in their own unit only.
    let seen = t.list(&t.recruiter_token, "").await;
    assert_eq!(
        find(&seen, t.member)["memberships"],
        json!([{ "business_unit_id": t.acme.unit.to_string(), "role": "interviewer" }])
    );

    testing::set_user_status(
        &t.app.pool,
        t.member,
        ats_core::auth::UserStatus::Deactivated,
    )
    .await;
    let active = t.list(&t.acme.owner_token, "?status=active").await;
    assert_eq!(active.len(), 3);
    let deactivated = t.list(&t.acme.owner_token, "?status=deactivated").await;
    assert_eq!(deactivated.len(), 1);
    assert_eq!(deactivated[0]["id"], t.member.to_string());
    let bad = t
        .call("GET", "/v1/users?status=gone", &t.acme.owner_token, None)
        .await;
    assert_eq!(bad.status, 400, "{}", bad.text);

    // A member whose memberships are all `client_reviewer` holds no `users.read`.
    testing::set_business_unit_state(&t.app.pool, t.second_unit, false, true).await;
    let reviewer = user(&t.app, t.acme.id, "client@example.com", OrgRole::Member).await;
    testing::insert_membership(
        &t.app.pool,
        t.acme.id,
        reviewer,
        t.second_unit,
        BusinessUnitRole::ClientReviewer,
    )
    .await;
    let token = common::session_for(&t.app.pool, t.acme.id, reviewer).await;
    assert_problem(
        &t.call("GET", "/v1/users", &token, None).await,
        403,
        "forbidden",
    );
}

/// `PATCH /v1/users/{id}`: names and roles, owner-only changes, the last owner, and promotion
/// removing memberships.
#[tokio::test]
async fn role_changes_follow_the_owner_rules_and_keep_an_owner() {
    let t = team().await;
    let uri = |id: UserId| format!("/v1/users/{id}");

    // A promotion to admin removes the member's memberships in the same transaction.
    let promoted = t
        .call(
            "PATCH",
            &uri(t.member),
            &t.admin_token,
            Some(json!({ "org_role": "admin", "display_name": " Mia " })),
        )
        .await;
    assert_eq!(promoted.status, 200, "{}", promoted.text);
    assert_eq!(promoted.json()["org_role"], "admin");
    assert_eq!(promoted.json()["display_name"], "Mia");
    assert_eq!(promoted.json()["memberships"], json!([]));
    let rows = testing::snapshot(&t.app.pool, "business_unit_memberships").await;
    assert!(
        !rows.iter().any(|row| row.contains(&t.member.to_string())),
        "{rows:?}"
    );
    // Demoting to member leaves them with none until memberships are set.
    let demoted = t
        .call(
            "PATCH",
            &uri(t.member),
            &t.admin_token,
            Some(json!({ "org_role": "member" })),
        )
        .await;
    assert_eq!(demoted.json()["memberships"], json!([]));

    // Admins never make, change, or remove an owner.
    assert_problem(
        &t.call(
            "PATCH",
            &uri(t.member),
            &t.admin_token,
            Some(json!({ "org_role": "owner" })),
        )
        .await,
        403,
        "forbidden",
    );
    assert_problem(
        &t.call(
            "PATCH",
            &uri(t.acme.owner),
            &t.admin_token,
            Some(json!({ "display_name": "X" })),
        )
        .await,
        403,
        "forbidden",
    );
    // Members manage no one.
    assert_problem(
        &t.call(
            "PATCH",
            &uri(t.member),
            &t.recruiter_token,
            Some(json!({ "display_name": "X" })),
        )
        .await,
        403,
        "forbidden",
    );

    // The last active owner cannot step down...
    let last = t
        .call(
            "PATCH",
            &uri(t.acme.owner),
            &t.acme.owner_token,
            Some(json!({ "org_role": "admin" })),
        )
        .await;
    assert_problem(&last, 409, "conflict");
    assert!(
        last.json()["detail"]
            .as_str()
            .unwrap()
            .contains("last active owner")
    );
    // ...until there is another one.
    let made_owner = t
        .call(
            "PATCH",
            &uri(t.admin),
            &t.acme.owner_token,
            Some(json!({ "org_role": "owner" })),
        )
        .await;
    assert_eq!(made_owner.json()["org_role"], "owner");
    let stepped_down = t
        .call(
            "PATCH",
            &uri(t.acme.owner),
            &t.acme.owner_token,
            Some(json!({ "org_role": "admin" })),
        )
        .await;
    assert_eq!(stepped_down.status, 200, "{}", stepped_down.text);
    assert_eq!(stepped_down.json()["org_role"], "admin");

    assert_eq!(
        error_codes(
            &t.call(
                "PATCH",
                &uri(t.recruiter),
                &t.admin_token,
                Some(json!({ "display_name": "  " }))
            )
            .await
        ),
        vec!["display_name.invalid_length"]
    );
    let unknown = t
        .call(
            "PATCH",
            &uri(t.recruiter),
            &t.admin_token,
            Some(json!({ "email": "x@example.com" })),
        )
        .await;
    assert_problem(&unknown, 422, "validation-failed");
    for missing in [UserId::new().to_string(), "nope".to_owned()] {
        let response = t
            .call(
                "PATCH",
                &format!("/v1/users/{missing}"),
                &t.admin_token,
                Some(json!({})),
            )
            .await;
        assert_problem(&response, 404, "not-found");
    }
}

/// `PUT /v1/users/{id}/memberships`: replaces the set, with every `422`, and `404` for a unit
/// of another organization.
#[tokio::test]
async fn memberships_are_replaced_as_a_set_with_their_rules() {
    let t = team().await;
    let other = org(&t.app, "other").await;
    let uri = |id: UserId| format!("/v1/users/{id}/memberships");
    let set = |items: Value| Some(items);

    let replaced = t
        .call(
            "PUT",
            &uri(t.member),
            &t.admin_token,
            set(json!([{ "business_unit_id": t.second_unit, "role": "recruiter" }])),
        )
        .await;
    assert_eq!(replaced.status, 200, "{}", replaced.text);
    assert_eq!(
        replaced.json()["memberships"],
        json!([{ "business_unit_id": t.second_unit.to_string(), "role": "recruiter" }])
    );
    let cleared = t
        .call("PUT", &uri(t.member), &t.admin_token, set(json!([])))
        .await;
    assert_eq!(cleared.json()["memberships"], json!([]));

    assert_eq!(
        error_codes(
            &t.call(
                "PUT",
                &uri(t.admin),
                &t.acme.owner_token,
                set(json!([{ "business_unit_id": t.acme.unit, "role": "recruiter" }]))
            )
            .await
        ),
        vec!["memberships.not_member"]
    );
    testing::set_business_unit_state(&t.app.pool, t.second_unit, true, false).await;
    assert_eq!(
        error_codes(
            &t.call(
                "PUT",
                &uri(t.member),
                &t.admin_token,
                set(json!([{ "business_unit_id": t.second_unit, "role": "recruiter" }]))
            )
            .await
        ),
        vec!["memberships.archived_unit"]
    );
    let foreign = t
        .call(
            "PUT",
            &uri(t.member),
            &t.admin_token,
            set(json!([{ "business_unit_id": other.unit, "role": "recruiter" }])),
        )
        .await;
    assert_problem(&foreign, 404, "not-found");
    // A caller without `users.manage` is refused before any lookup (ADR 0007 §1).
    let refused = t
        .call(
            "PUT",
            &uri(t.member),
            &t.recruiter_token,
            set(json!([{ "business_unit_id": other.unit, "role": "recruiter" }])),
        )
        .await;
    assert_problem(&refused, 403, "forbidden");
    assert_problem(
        &t.call("PUT", &uri(other.owner), &t.admin_token, set(json!([])))
            .await,
        404,
        "not-found",
    );
    assert_problem(
        &t.call("PUT", &uri(t.member), &t.recruiter_token, set(json!([])))
            .await,
        403,
        "forbidden",
    );
    let not_array = t
        .call(
            "PUT",
            &uri(t.member),
            &t.admin_token,
            set(json!({ "business_unit_id": t.acme.unit })),
        )
        .await;
    assert_problem(&not_array, 422, "validation-failed");
}

/// AC 3: a deactivated user's sessions end before the response; they cannot sign in until
/// reactivated. Nobody deactivates themselves, and admins never deactivate owners.
#[tokio::test]
async fn deactivation_ends_every_session_before_the_response() {
    let t = team().await;
    let second_session = common::session_for(&t.app.pool, t.acme.id, t.recruiter).await;
    assert_eq!(
        common::me(&t.app.router, &t.recruiter_token).await.status,
        200
    );

    let deactivated = t
        .call(
            "POST",
            &format!("/v1/users/{}/deactivate", t.recruiter),
            &t.admin_token,
            None,
        )
        .await;
    assert_eq!(deactivated.status, 200, "{}", deactivated.text);
    assert_eq!(deactivated.json()["status"], "deactivated");
    for token in [&t.recruiter_token, &second_session] {
        let response = common::me(&t.app.router, token).await;
        assert_problem(&response, 401, "unauthenticated");
    }
    // The sessions are revoked: their rows stay for the purge, flagged, and no
    // other user's session is flagged.
    let rows = testing::snapshot(&t.app.pool, "sessions").await;
    for row in rows
        .iter()
        .filter(|row| row.contains(&t.recruiter.to_string()))
    {
        assert!(
            !row.contains("\"revoked_at\":null"),
            "a deactivated user's session is not revoked: {row}"
        );
    }
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains(&t.recruiter.to_string()))
            .count(),
        2,
        "{rows:?}"
    );
    let sign_in = common::sign_in(&t.app.router, "acme", "rec@example.com", PASSWORD).await;
    assert_problem(&sign_in, 401, "invalid-credentials");
    // Deactivating again is harmless.
    let again = t
        .call(
            "POST",
            &format!("/v1/users/{}/deactivate", t.recruiter),
            &t.admin_token,
            None,
        )
        .await;
    assert_eq!(again.status, 200);

    let reactivated = t
        .call(
            "POST",
            &format!("/v1/users/{}/reactivate", t.recruiter),
            &t.admin_token,
            None,
        )
        .await;
    assert_eq!(reactivated.json()["status"], "active");
    let sign_in = common::sign_in(&t.app.router, "acme", "rec@example.com", PASSWORD).await;
    assert_eq!(sign_in.status, 200, "{}", sign_in.text);
    assert_eq!(
        sign_in.json()["business_units"][0]["role"],
        "recruiter",
        "memberships survive deactivation"
    );
    let recruiter_token = sign_in.session_cookie();

    let own = t
        .call(
            "POST",
            &format!("/v1/users/{}/deactivate", t.admin),
            &t.admin_token,
            None,
        )
        .await;
    assert_problem(&own, 409, "conflict");
    assert!(
        own.json()["detail"]
            .as_str()
            .unwrap()
            .contains("your own account")
    );
    let owner_self = t
        .call(
            "POST",
            &format!("/v1/users/{}/deactivate", t.acme.owner),
            &t.acme.owner_token,
            None,
        )
        .await;
    assert_problem(&owner_self, 409, "conflict");
    for action in ["deactivate", "reactivate"] {
        let response = t
            .call(
                "POST",
                &format!("/v1/users/{}/{action}", t.acme.owner),
                &t.admin_token,
                None,
            )
            .await;
        assert_problem(&response, 403, "forbidden");
        let response = t
            .call(
                "POST",
                &format!("/v1/users/{}/{action}", t.member),
                &recruiter_token,
                None,
            )
            .await;
        assert_problem(&response, 403, "forbidden");
    }
    assert_eq!(
        common::me(&t.app.router, &t.acme.owner_token).await.status,
        200
    );
}

/// The last-owner rule holds on deactivation too: an owner deactivates another owner only while
/// one active owner remains.
#[tokio::test]
async fn an_owner_can_deactivate_another_owner_but_not_the_last_one() {
    let t = team().await;
    let co_owner = user(&t.app, t.acme.id, "co@example.com", OrgRole::Owner).await;
    let co_token = common::session_for(&t.app.pool, t.acme.id, co_owner).await;
    let deactivated = t
        .call(
            "POST",
            &format!("/v1/users/{co_owner}/deactivate"),
            &t.acme.owner_token,
            None,
        )
        .await;
    assert_eq!(deactivated.status, 200, "{}", deactivated.text);
    assert_problem(
        &common::me(&t.app.router, &co_token).await,
        401,
        "unauthenticated",
    );
    // The remaining owner is now the last one, and their own account.
    let last = t
        .call(
            "POST",
            &format!("/v1/users/{}/deactivate", t.acme.owner),
            &t.acme.owner_token,
            None,
        )
        .await;
    assert_problem(&last, 409, "conflict");
    let owners = t.list(&t.acme.owner_token, "?status=active").await;
    assert_eq!(
        owners.iter().filter(|u| u["org_role"] == "owner").count(),
        1
    );
}
