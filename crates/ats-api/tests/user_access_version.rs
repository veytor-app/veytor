//! A user write refuses a state its caller has not seen (spec §7.5, `access_version`), on a real
//! PostgreSQL 17 database as a role that cannot bypass row-level security.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, UserId};
use ats_core::testing;
use serde_json::{Value, json};
use tokio::sync::Barrier;

use common::team::{Org, assert_problem, error_codes, org};
use common::{AuthApp, CapturedLogs, TestResponse};

struct Team {
    app: AuthApp,
    acme: Org,
    second_unit: BusinessUnitId,
    admin_token: String,
    /// A member who is a recruiter in the first unit: holds `users.read`, not `users.manage`.
    recruiter_token: String,
    /// A member who is an interviewer in the first unit.
    member: UserId,
}

async fn team() -> Team {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let second_unit = testing::create_business_unit(&app.pool, acme.id, "Second").await;
    let mut ids = Vec::new();
    for (email, role) in [
        ("admin@example.com", OrgRole::Admin),
        ("rec@example.com", OrgRole::Member),
        ("member@example.com", OrgRole::Member),
    ] {
        ids.push(testing::insert_user(&app.pool, acme.id, email, role, None).await);
    }
    for (user, role) in [
        (ids[1], BusinessUnitRole::Recruiter),
        (ids[2], BusinessUnitRole::Interviewer),
    ] {
        testing::insert_membership(&app.pool, acme.id, user, acme.unit, role).await;
    }
    let admin_token = common::session_for(&app.pool, acme.id, ids[0]).await;
    let recruiter_token = common::session_for(&app.pool, acme.id, ids[1]).await;
    Team {
        member: ids[2],
        app,
        acme,
        second_unit,
        admin_token,
        recruiter_token,
    }
}

impl Team {
    /// The user as `GET /v1/users` shows them to `token`.
    async fn seen_by(&self, token: &str, id: UserId) -> Value {
        let response = common::call(&self.app.router, "GET", "/v1/users", token, None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()["users"]
            .as_array()
            .unwrap()
            .iter()
            .find(|user| user["id"] == id.to_string())
            .expect("the user is listed")
            .clone()
    }

    async fn version(&self, id: UserId) -> String {
        let user = self.seen_by(&self.acme.owner_token, id).await;
        user["access_version"]
            .as_str()
            .expect("a version")
            .to_owned()
    }

    async fn put(
        &self,
        token: &str,
        id: UserId,
        version: Option<&str>,
        set: Value,
    ) -> TestResponse {
        let query = version.map_or_else(String::new, |v| format!("?expected_access_version={v}"));
        let uri = format!("/v1/users/{id}/memberships{query}");
        common::call(&self.app.router, "PUT", &uri, token, Some(set)).await
    }

    async fn patch(&self, token: &str, id: UserId, body: Value) -> TestResponse {
        let uri = format!("/v1/users/{id}");
        common::call(&self.app.router, "PATCH", &uri, token, Some(body)).await
    }

    fn one(&self, unit: BusinessUnitId, role: &str) -> Value {
        json!([{ "business_unit_id": unit, "role": role }])
    }

    /// The stored roles and memberships.
    async fn stored(&self) -> (Vec<String>, Vec<String>) {
        (
            testing::snapshot(&self.app.pool, "users").await,
            testing::snapshot(&self.app.pool, "business_unit_memberships").await,
        )
    }
}

fn answered_version(response: &TestResponse) -> String {
    assert_eq!(response.status, 200, "{}", response.text);
    response.json()["access_version"]
        .as_str()
        .expect("a version")
        .to_owned()
}

#[tokio::test]
async fn an_out_of_date_set_is_refused_after_a_removal_and_after_an_addition() {
    let t = team().await;
    let owner = &t.acme.owner_token;

    let seen = t.version(t.member).await;
    let removed = t.put(owner, t.member, Some(&seen), json!([])).await;
    assert_ne!(answered_version(&removed), seen);
    let before = t.stored().await;
    let stale = t
        .put(
            &t.admin_token,
            t.member,
            Some(&seen),
            t.one(t.acme.unit, "recruiter"),
        )
        .await;
    assert_problem(&stale, 409, "user-access-changed");
    assert_eq!(t.stored().await, before);

    let seen = t.version(t.member).await;
    let added = t
        .put(
            owner,
            t.member,
            Some(&seen),
            t.one(t.second_unit, "recruiter"),
        )
        .await;
    assert_eq!(added.status, 200, "{}", added.text);
    let before = t.stored().await;
    let stale = t
        .put(&t.admin_token, t.member, Some(&seen), json!([]))
        .await;
    assert_problem(&stale, 409, "user-access-changed");
    assert_eq!(t.stored().await, before);
}

#[tokio::test]
async fn an_out_of_date_user_change_is_refused_also_when_the_role_is_stored() {
    let t = team().await;
    let seen = t.version(t.member).await;
    t.put(&t.acme.owner_token, t.member, None, json!([])).await;
    let before = t.stored().await;
    for body in [
        json!({ "org_role": "member", "expected_access_version": seen }),
        json!({ "org_role": "admin", "expected_access_version": seen }),
        json!({ "display_name": "Renamed", "expected_access_version": seen }),
    ] {
        let response = t.patch(&t.admin_token, t.member, body).await;
        assert_problem(&response, 409, "user-access-changed");
        assert_eq!(t.stored().await, before);
    }
}

#[tokio::test]
async fn the_version_of_a_change_answer_covers_the_next_write() {
    let t = team().await;
    let owner = &t.acme.owner_token;
    let seen = t.version(t.member).await;
    let promoted = t
        .patch(
            owner,
            t.member,
            json!({ "org_role": "admin", "expected_access_version": seen }),
        )
        .await;
    let demoted = t
        .patch(
            owner,
            t.member,
            json!({ "org_role": "member", "expected_access_version": answered_version(&promoted) }),
        )
        .await;
    let version = answered_version(&demoted);
    let set = t
        .put(
            owner,
            t.member,
            Some(&version),
            t.one(t.acme.unit, "recruiter"),
        )
        .await;
    assert_eq!(set.status, 200, "{}", set.text);

    let demoted = t
        .patch(owner, t.member, json!({ "org_role": "member" }))
        .await;
    let version = answered_version(&demoted);
    t.put(owner, t.member, None, json!([])).await;
    let stale = t
        .put(
            owner,
            t.member,
            Some(&version),
            t.one(t.acme.unit, "recruiter"),
        )
        .await;
    assert_problem(&stale, 409, "user-access-changed");
}

#[tokio::test]
async fn a_resend_of_a_set_that_is_stored_succeeds() {
    let t = team().await;
    let seen = t.version(t.member).await;
    let set = t.one(t.second_unit, "recruiter");
    for _ in 0..2 {
        let response = t
            .put(&t.admin_token, t.member, Some(&seen), set.clone())
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
    }

    // Only for a member: an empty set is what a promoted user holds, and it is still refused.
    let seen = t.version(t.member).await;
    t.patch(
        &t.acme.owner_token,
        t.member,
        json!({ "org_role": "admin" }),
    )
    .await;
    let stale = t
        .put(&t.acme.owner_token, t.member, Some(&seen), json!([]))
        .await;
    assert_problem(&stale, 409, "user-access-changed");
}

#[tokio::test]
async fn of_two_writes_with_one_version_exactly_one_commits() {
    let t = Arc::new(team().await);
    let seen = t.version(t.member).await;
    let barrier = Arc::new(Barrier::new(2));
    let writes = [
        t.one(t.acme.unit, "recruiter"),
        t.one(t.second_unit, "recruiter"),
    ]
    .map(|set| {
        let (t, seen, barrier) = (t.clone(), seen.clone(), barrier.clone());
        tokio::spawn(async move {
            barrier.wait().await;
            t.put(&t.admin_token, t.member, Some(&seen), set).await
        })
    });
    let mut statuses = Vec::new();
    for write in writes {
        statuses.push(write.await.expect("the request runs").status.as_u16());
    }
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 409]);
}

#[tokio::test]
async fn without_a_version_both_routes_write_as_before() {
    let t = team().await;
    t.put(&t.acme.owner_token, t.member, None, json!([])).await;
    let set = t
        .put(
            &t.admin_token,
            t.member,
            None,
            t.one(t.acme.unit, "recruiter"),
        )
        .await;
    assert_eq!(set.status, 200, "{}", set.text);
    let renamed = t
        .patch(
            &t.admin_token,
            t.member,
            json!({ "display_name": "Renamed" }),
        )
        .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
}

#[tokio::test]
async fn only_a_manager_of_users_reads_a_version_and_it_covers_every_membership() {
    let t = team().await;
    let seen = t.seen_by(&t.recruiter_token, t.member).await;
    assert_eq!(seen.get("access_version"), Some(&Value::Null), "{seen}");

    // A unit that is archived still counts.
    testing::set_business_unit_state(&t.app.pool, t.second_unit, true, false).await;
    let before = t.version(t.member).await;
    testing::insert_membership(
        &t.app.pool,
        t.acme.id,
        t.member,
        t.second_unit,
        BusinessUnitRole::Recruiter,
    )
    .await;
    assert_ne!(t.version(t.member).await, before);
}

#[tokio::test]
async fn authentication_permission_and_existence_answer_before_the_conflict() {
    let t = team().await;
    let other = org(&t.app, "other").await;
    let stale = "0".repeat(64);
    let patch = json!({ "org_role": "member", "expected_access_version": stale });
    for (token, id, status, slug) in [
        ("no-such-session", t.member, 401, "unauthenticated"),
        (t.recruiter_token.as_str(), t.member, 403, "forbidden"),
        (t.admin_token.as_str(), t.acme.owner, 403, "forbidden"),
        (t.admin_token.as_str(), other.owner, 404, "not-found"),
    ] {
        let put = t.put(token, id, Some(&stale), json!([])).await;
        assert_problem(&put, status, slug);
        let patched = t.patch(token, id, patch.clone()).await;
        assert_problem(&patched, status, slug);
    }
    let unit = t.one(other.unit, "recruiter");
    let response = t.put(&t.admin_token, t.member, Some(&stale), unit).await;
    assert_problem(&response, 404, "not-found");
}

#[tokio::test]
async fn a_value_no_read_gives_is_a_validation_error() {
    let t = team().await;
    for bad in ["", "abc", &"A".repeat(64)] {
        let put = t.put(&t.admin_token, t.member, Some(bad), json!([])).await;
        assert_eq!(
            error_codes(&put),
            ["expected_access_version.invalid_format"]
        );
        let patched = t
            .patch(
                &t.admin_token,
                t.member,
                json!({ "expected_access_version": bad }),
            )
            .await;
        assert_eq!(
            error_codes(&patched),
            ["expected_access_version.invalid_format"]
        );
    }
}

#[tokio::test]
async fn a_refused_write_logs_no_change_event() {
    let t = team().await;
    let stale = "0".repeat(64);
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let put = t
        .put(&t.admin_token, t.member, Some(&stale), json!([]))
        .await;
    assert_problem(&put, 409, "user-access-changed");
    let body = json!({ "org_role": "admin", "expected_access_version": stale });
    let patched = t.patch(&t.admin_token, t.member, body).await;
    assert_problem(&patched, 409, "user-access-changed");
    let logged = logs.contents();
    assert!(!logged.contains("team.user."), "{logged}");
}

#[tokio::test]
async fn a_stale_write_is_refused_before_the_set_is_validated() {
    let t = team().await;
    testing::set_business_unit_state(&t.app.pool, t.second_unit, true, false).await;
    let set = t.one(t.second_unit, "recruiter");
    let unversioned = t.put(&t.admin_token, t.member, None, set.clone()).await;
    assert_eq!(error_codes(&unversioned), ["memberships.archived_unit"]);

    let stale = "0".repeat(64);
    let response = t.put(&t.admin_token, t.member, Some(&stale), set).await;
    assert_problem(&response, 409, "user-access-changed");
}

/// The refusal comes after the credential check, so the use of the credential is recorded
/// (spec §7.1 step 4).
#[tokio::test]
async fn a_refused_write_still_records_the_use_of_the_credential() {
    let t = team().await;
    let key = common::call(
        &t.app.router,
        "POST",
        "/v1/api-keys",
        &t.acme.owner_token,
        Some(json!({ "name": "CI", "grant": { "role": "admin" } })),
    )
    .await;
    assert_eq!(key.status, 201, "{}", key.text);
    let key = key.json()["key"].as_str().expect("a key").to_owned();
    let stale = "0".repeat(64);
    let writes = [
        (
            "PUT",
            format!(
                "/v1/users/{}/memberships?expected_access_version={stale}",
                t.member
            ),
            json!([]),
        ),
        (
            "PATCH",
            format!("/v1/users/{}", t.member),
            json!({ "expected_access_version": stale }),
        ),
    ];

    for (step, (method, uri, body)) in (1..).zip(writes) {
        // Far enough apart for each extension to be due.
        t.app
            .clock
            .set(common::start_time() + Duration::from_secs(600 * step));
        let sessions = testing::snapshot(&t.app.pool, "sessions").await;
        let response = common::call(
            &t.app.router,
            method,
            &uri,
            &t.admin_token,
            Some(body.clone()),
        )
        .await;
        assert_problem(&response, 409, "user-access-changed");
        assert_ne!(
            testing::snapshot(&t.app.pool, "sessions").await,
            sessions,
            "{method}: the session's activity"
        );

        let keys = testing::snapshot(&t.app.pool, "api_keys").await;
        let request = axum::http::Request::builder()
            .method(method)
            .uri(&uri)
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .expect("a request");
        let response = common::send(&t.app.router, request).await;
        assert_problem(&response, 409, "user-access-changed");
        assert_ne!(
            testing::snapshot(&t.app.pool, "api_keys").await,
            keys,
            "{method}: the key's last use"
        );
    }
}
