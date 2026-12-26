//! Bearer authentication for API keys (spec §7.1, §7.3, §7.5, §7.6, §7.7; S8a2 items
//! 1-5, 9-13, 15).

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_core::ai::{Clock, ManualClock};
use ats_core::auth::OrgRole;
use ats_core::auth::api_keys::ApiKeyToken;
use ats_core::auth::permissions::{ApiKeyGrant, BusinessUnitRole};
use ats_core::auth::sessions;
use ats_core::email::RecordingEmailSender;
use ats_core::ids::{ApiKeyId, BusinessUnitId, OrganizationId, UserId};
use ats_core::repo;
use ats_core::testing;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use sqlx::PgPool;

use common::team::{self, OWNER_EMAIL, OWNER_PASSWORD};
use common::{AuthApp, ORIGIN, TestResponse, call, from_peer, send, session_for};

const FOREIGN_ORIGIN: &str = "https://evil.example.com";

struct Org {
    id: OrganizationId,
    unit: BusinessUnitId,
    other_unit: BusinessUnitId,
    owner: UserId,
    owner_token: String,
}

async fn org(app: &AuthApp, slug: &str) -> Org {
    let (id, unit) = testing::create_organization(&app.pool, slug).await;
    let other_unit = testing::create_business_unit(&app.pool, id, "Other unit").await;
    let owner = testing::insert_user(
        &app.pool,
        id,
        &format!("owner@{slug}.example"),
        OrgRole::Owner,
        None,
    )
    .await;
    let owner_token = session_for(&app.pool, id, owner).await;
    Org {
        id,
        unit,
        other_unit,
        owner,
        owner_token,
    }
}

/// Creates a key through the API and returns its ID and full key.
async fn created(app: &AuthApp, token: &str, grant: Value) -> (String, String) {
    let name = format!("Key {}", uuid::Uuid::new_v4().simple());
    let response = call(
        &app.router,
        "POST",
        "/v1/api-keys",
        token,
        Some(json!({ "name": name, "grant": grant })),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.text);
    let body = response.json();
    (
        body["api_key"]["id"].as_str().unwrap().to_owned(),
        body["key"].as_str().unwrap().to_owned(),
    )
}

/// Creates a key that expires one second after the test start; advancing the clock past
/// that instant ([`expire_keys`]) makes it a non-authenticating key of item 9 (i).
async fn expiring(app: &AuthApp, token: &str) -> (String, String) {
    let response = call(
        &app.router,
        "POST",
        "/v1/api-keys",
        token,
        Some(json!({
            "name": format!("Expiring {}", uuid::Uuid::new_v4().simple()),
            "grant": { "role": "admin" },
            "expires_at": "2026-11-30T10:00:01Z",
        })),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.text);
    let body = response.json();
    (
        body["api_key"]["id"].as_str().unwrap().to_owned(),
        body["key"].as_str().unwrap().to_owned(),
    )
}

fn expire_keys(app: &AuthApp) {
    app.clock
        .set(common::start_time() + SignedDuration::from_secs(2));
}

/// One request with an optional `Authorization` header value, an optional single cookie
/// header value, an optional `Origin` (absent when `None`), and an optional JSON body.
async fn key_send(
    app: &AuthApp,
    method: &str,
    uri: &str,
    authorization: Option<&str>,
    cookie: Option<String>,
    origin: Option<&str>,
    body: Option<Value>,
) -> TestResponse {
    send_on(
        &app.router,
        method,
        uri,
        authorization,
        cookie,
        origin,
        body,
    )
    .await
}

async fn send_on(
    router: &Router,
    method: &str,
    uri: &str,
    authorization: Option<&str>,
    cookie: Option<String>,
    origin: Option<&str>,
    body: Option<Value>,
) -> TestResponse {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(origin) = origin {
        builder = builder.header("origin", origin);
    }
    if let Some(authorization) = authorization {
        builder = builder.header("authorization", authorization);
    }
    if let Some(cookie) = cookie {
        builder = builder.header("cookie", cookie);
    }
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    send(router, from_peer(request, common::PEER)).await
}

fn bearer(key: &str) -> String {
    format!("Bearer {key}")
}

fn session_cookie(token: &str) -> String {
    format!("__Host-talvoro_session={token}")
}

fn assert_problem(response: &TestResponse, status: u16, slug: &str) {
    team::assert_problem(response, status, slug);
}

fn assert_no_set_cookie(response: &TestResponse) {
    assert!(
        !response.headers.contains_key("set-cookie"),
        "no Set-Cookie on a refused request: {}",
        response.text
    );
}

/// A well-formed key that matches no row.
fn unknown_key() -> String {
    ApiKeyToken::generate().expose().to_owned()
}

/// The key ID of a valid key presented with another key's secret.
fn wrong_secret(key: &str) -> String {
    let id = &key[4..21];
    let other = ApiKeyToken::generate().expose().to_owned();
    let secret = &other[21..];
    format!("tlv_{id}{secret}")
}

async fn revoke(app: &AuthApp, token: &str, id: &str) {
    let response = call(
        &app.router,
        "DELETE",
        &format!("/v1/api-keys/{id}"),
        token,
        None,
    )
    .await;
    assert_eq!(response.status, 204, "{}", response.text);
}

async fn last_used(pool: &PgPool, organization: OrganizationId, id: &str) -> Option<Timestamp> {
    let mut tx = testing::tenant_tx(pool, organization).await;
    let key = repo::api_keys::get(&mut tx, ApiKeyId::from_uuid(id.parse().unwrap()))
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    key.last_used_at
}

async fn begin_tenant_transaction<'a>(
    organization: OrganizationId,
    connection: &'a mut sqlx::pool::PoolConnection<sqlx::Postgres>,
) -> sqlx::Transaction<'a, sqlx::Postgres> {
    use sqlx::Connection;
    let mut tx = connection.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(organization.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn set_last_used(pool: &PgPool, organization: OrganizationId, id: &str, at: Timestamp) {
    let mut connection = pool.acquire().await.unwrap();
    let mut tx = begin_tenant_transaction(organization, &mut connection).await;
    let updated = sqlx::query(
        "UPDATE api_keys SET last_used_at = $3::timestamptz \
         WHERE organization_id = $1 AND id = $2",
    )
    .bind(organization.as_uuid())
    .bind(id.parse::<uuid::Uuid>().unwrap())
    .bind(at.to_string())
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(updated.rows_affected(), 1, "set last_used_at for {id}");
    tx.commit().await.unwrap();
}

async fn user_row(app: &AuthApp, organization: OrganizationId, user: UserId) -> repo::users::User {
    let mut tx = testing::tenant_tx(&app.pool, organization).await;
    let row = repo::users::get(&mut tx, user).await.unwrap().unwrap();
    tx.commit().await.unwrap();
    row
}

#[tokio::test]
async fn a_valid_key_authenticates_and_me_describes_it() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-bearer").await;
    let (admin_id, admin_key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;

    let me = key_send(
        &app,
        "GET",
        "/v1/me",
        Some(&bearer(&admin_key)),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(me.status, 200, "{}", me.text);
    let body = me.json();
    assert_eq!(body["user"], Value::Null);
    assert_eq!(body["api_key"]["id"], admin_id);
    assert_eq!(
        body["api_key"]["display_prefix"],
        format!("tlv_{}", &admin_key[4..20])
    );
    assert_eq!(
        body["api_key"]["grant"],
        json!({ "role": "admin", "business_unit_id": null })
    );
    assert_eq!(body["organization"]["id"], acme.id.to_string());
    let granted: Vec<String> = body["permissions"]["organization"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect();
    for permission in [
        "organization.read",
        "organization.manage",
        "business_units.manage",
        "users.manage",
        "users.read",
        "privacy.read",
    ] {
        assert!(
            granted.iter().any(|p| p == permission),
            "{permission}: {granted:?}"
        );
    }
    for permission in [
        "api_keys.manage",
        "llm_credentials.manage",
        "privacy.manage",
        "messaging.manage",
        "owners.manage",
    ] {
        assert!(
            !granted.iter().any(|p| p == permission),
            "{permission} must never be held by a key: {granted:?}"
        );
    }

    // A business unit key: only its unit, with its role, and only `organization.read`.
    let (_, recruiter_key) = created(
        &app,
        &acme.owner_token,
        json!({ "role": "recruiter", "business_unit_id": acme.unit }),
    )
    .await;
    let me = key_send(
        &app,
        "GET",
        "/v1/me",
        Some(&bearer(&recruiter_key)),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(me.status, 200, "{}", me.text);
    let body = me.json();
    assert_eq!(body["user"], Value::Null);
    let units: Vec<&Value> = body["business_units"].as_array().unwrap().iter().collect();
    assert_eq!(units.len(), 1, "{body}");
    assert_eq!(units[0]["id"], acme.unit.to_string());
    assert_eq!(units[0]["role"], "recruiter");
    assert_eq!(
        body["permissions"]["organization"],
        json!(["organization.read"])
    );

    // The admin key writes with no `Origin` at all (§7.1 step 2 exemption); the unit key
    // is authenticated, then refused for lack of `business_units.manage`.
    let unit_body = || json!({ "name": format!("Made {}", uuid::Uuid::new_v4().simple()), "country_code": "BR" });
    let made = key_send(
        &app,
        "POST",
        "/v1/business-units",
        Some(&bearer(&admin_key)),
        None,
        None,
        Some(unit_body()),
    )
    .await;
    assert_eq!(made.status, 201, "{}", made.text);
    let refused = key_send(
        &app,
        "POST",
        "/v1/business-units",
        Some(&bearer(&recruiter_key)),
        None,
        None,
        Some(unit_body()),
    )
    .await;
    assert_problem(&refused, 403, "forbidden");
}

#[tokio::test]
async fn revoked_expired_unknown_and_wrong_secret_keys_get_401() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-bearer-401").await;
    let (_, valid) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let (revoked_id, revoked) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    revoke(&app, &acme.owner_token, &revoked_id).await;

    for (label, key) in [
        ("unknown", unknown_key()),
        ("wrong secret", wrong_secret(&valid)),
        ("display prefix", format!("tlv_{}", &valid[4..20])),
        ("revoked", revoked),
    ] {
        let response = key_send(&app, "GET", "/v1/me", Some(&bearer(&key)), None, None, None).await;
        assert_problem(&response, 401, "unauthenticated");
        let _ = label;
    }

    // An expired key (the clock passes its `expires_at`) authenticates no longer.
    let response = call(
        &app.router,
        "POST",
        "/v1/api-keys",
        &acme.owner_token,
        Some(json!({
            "name": "Expiring",
            "grant": { "role": "admin" },
            "expires_at": "2026-11-30T11:00:00Z",
        })),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.text);
    let expiring = response.json()["key"].as_str().unwrap().to_owned();
    let before = key_send(
        &app,
        "GET",
        "/v1/me",
        Some(&bearer(&expiring)),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(before.status, 200, "{}", before.text);
    app.clock.set("2026-11-30T11:00:00Z".parse().unwrap());
    let after = key_send(
        &app,
        "GET",
        "/v1/me",
        Some(&bearer(&expiring)),
        None,
        None,
        None,
    )
    .await;
    assert_problem(&after, 401, "unauthenticated");
}

#[tokio::test]
async fn mixed_credentials_get_401_after_the_origin_check() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-mixed").await;
    let (_, key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;

    for cookie in [
        session_cookie(&acme.owner_token),
        "__Host-talvoro_portal=anything".to_owned(),
    ] {
        let response = key_send(
            &app,
            "GET",
            "/v1/me",
            Some(&bearer(&key)),
            Some(cookie.clone()),
            None,
            None,
        )
        .await;
        assert_problem(&response, 401, "unauthenticated");
    }

    // On an unsafe route the `Origin` check runs first (§7.1 step 2 before step 3):
    // a missing or foreign `Origin` is `403`, the correct one lets the `401` through,
    // and nothing is written in any case.
    let units_before = call(
        &app.router,
        "GET",
        "/v1/business-units",
        &acme.owner_token,
        None,
    )
    .await
    .json()["business_units"]
        .as_array()
        .unwrap()
        .len();
    for (origin, status, slug) in [
        (None, 403, "csrf-rejected"),
        (Some(FOREIGN_ORIGIN), 403, "csrf-rejected"),
        (Some(ORIGIN), 401, "unauthenticated"),
    ] {
        let response = key_send(
            &app,
            "POST",
            "/v1/business-units",
            Some(&bearer(&key)),
            Some(session_cookie(&acme.owner_token)),
            origin,
            Some(json!({ "name": "Mixed", "country_code": "BR" })),
        )
        .await;
        assert_problem(&response, status, slug);
        assert_no_set_cookie(&response);
    }
    let units_after = call(
        &app.router,
        "GET",
        "/v1/business-units",
        &acme.owner_token,
        None,
    )
    .await
    .json()["business_units"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(units_after, units_before);
    // The session of the mixed request is still valid.
    let me = common::me(&app.router, &acme.owner_token).await;
    assert_eq!(me.status, 200, "{}", me.text);
}

#[tokio::test]
async fn only_a_valid_key_skips_the_origin_check_on_a_key_route() {
    // The item 9 (i)/(ii) cases run on `POST /v1/business-units` here; S8a3 runs them again on
    // `POST /v1/invitations` in `invitation_issuance_refuses_the_credentials_the_origin_rules_refuse`.
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-origin").await;
    let (_, valid) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let (revoked_id, revoked) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    revoke(&app, &acme.owner_token, &revoked_id).await;
    let start: Timestamp = common::start_time();
    let non_authenticating: Vec<(String, Option<Timestamp>)> = vec![
        (unknown_key(), None),
        (revoked.clone(), None),
        (wrong_secret(&valid), None),
    ];
    let expired = {
        let response = call(
            &app.router,
            "POST",
            "/v1/api-keys",
            &acme.owner_token,
            Some(json!({
                "name": "Expired key",
                "grant": { "role": "admin" },
                "expires_at": "2026-11-30T10:00:01Z",
            })),
        )
        .await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()["key"].as_str().unwrap().to_owned()
    };
    app.clock.set(start + SignedDuration::from_secs(2));

    let body = || json!({ "name": format!("Origin {}", uuid::Uuid::new_v4().simple()), "country_code": "BR" });
    let mut cases: Vec<String> = non_authenticating
        .iter()
        .map(|(key, _)| key.clone())
        .collect();
    cases.push(expired);
    // Rule 3 changes nothing: snapshot the stored units and the expired key's
    // `last_used_at` before the refused cases.
    let units_before = call(
        &app.router,
        "GET",
        "/v1/business-units",
        &acme.owner_token,
        None,
    )
    .await
    .json()["business_units"]
        .as_array()
        .unwrap()
        .len();
    let expired_key = cases.last().unwrap().clone();
    let expired_id = {
        let row_id = &expired_key[4..20];
        let listed = call(&app.router, "GET", "/v1/api-keys", &acme.owner_token, None).await;
        let listed = listed.json();
        listed["api_keys"]
            .as_array()
            .unwrap()
            .iter()
            .find(|k| k["display_prefix"] == format!("tlv_{row_id}"))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let expired_before = last_used(&app.pool, acme.id, &expired_id).await;
    for key in &cases {
        for origin in [Some(FOREIGN_ORIGIN), None] {
            let response = key_send(
                &app,
                "POST",
                "/v1/business-units",
                Some(&bearer(key)),
                None,
                origin,
                Some(body()),
            )
            .await;
            assert_problem(&response, 403, "csrf-rejected");
        }
    }
    // The eight `403` cases stored no unit, and the expired key (foreign and missing
    // `Origin`) recorded no use.
    let units_after = call(
        &app.router,
        "GET",
        "/v1/business-units",
        &acme.owner_token,
        None,
    )
    .await
    .json()["business_units"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(units_after, units_before);
    assert_eq!(
        last_used(&app.pool, acme.id, &expired_id).await,
        expired_before
    );
    // The expired key with the correct `Origin` gets `401`, and records no use either.
    let response = key_send(
        &app,
        "POST",
        "/v1/business-units",
        Some(&bearer(&expired_key)),
        None,
        Some(ORIGIN),
        Some(body()),
    )
    .await;
    assert_problem(&response, 401, "unauthenticated");
    assert_eq!(
        last_used(&app.pool, acme.id, &expired_id).await,
        expired_before
    );

    // Control: the valid key with no `Origin` header gets `201`.
    let made = key_send(
        &app,
        "POST",
        "/v1/business-units",
        Some(&bearer(&valid)),
        None,
        None,
        Some(body()),
    )
    .await;
    assert_eq!(made.status, 201, "{}", made.text);
}

#[tokio::test]
async fn team_operations_refuse_keys_that_do_not_authenticate_and_mixed_credentials() {
    use ats_core::auth::permissions::BusinessUnitRole as Role;

    let mail = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(mail.clone()).await;
    let acme = org(&app, "acme-team-closed").await;
    let member = testing::insert_user(
        &app.pool,
        acme.id,
        "member@acme-team-closed.example",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(&app.pool, acme.id, member, acme.unit, Role::Recruiter).await;
    let memberships_before = {
        let mut tx = testing::tenant_tx(&app.pool, acme.id).await;
        let memberships = repo::memberships::for_user(&mut tx, member).await.unwrap();
        tx.commit().await.unwrap();
        memberships
    };
    let member_token = session_for(&app.pool, acme.id, member).await;
    let (invitation_id, _) = testing::insert_invitation(
        &app.pool,
        acme.id,
        acme.owner,
        "pending@acme-team-closed.example",
        OrgRole::Member,
        &[],
        common::start_time(),
    )
    .await;
    let (_, admin_key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let (revoked_id, revoked_key) =
        created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    revoke(&app, &acme.owner_token, &revoked_id).await;
    let (_, expired_key) = expiring(&app, &acme.owner_token).await;
    expire_keys(&app);

    // (method, uri, body) of every §7.5 operation that needs `users.manage`, on member
    // targets (S8a2 rule 4; a valid key's own cases are in `team_keys.rs` since S8a3).
    let member_uri = member.to_string();
    let invitation_uri = format!("/v1/invitations/{invitation_id}");
    let unsafe_ops: Vec<(&str, String, Option<Value>)> = vec![
        (
            "POST",
            "/v1/invitations".to_owned(),
            Some(
                json!({ "email": "new@acme-team-closed.example", "org_role": "member", "memberships": [] }),
            ),
        ),
        ("POST", format!("{invitation_uri}/resend"), None),
        ("DELETE", invitation_uri.clone(), None),
        (
            "PATCH",
            format!("/v1/users/{member_uri}"),
            Some(json!({ "display_name": "Taken Over" })),
        ),
        (
            "PUT",
            format!("/v1/users/{member_uri}/memberships"),
            Some(json!([])),
        ),
        ("POST", format!("/v1/users/{member_uri}/deactivate"), None),
        ("POST", format!("/v1/users/{member_uri}/reactivate"), None),
    ];

    // Each non-authenticating key of item 9 (i) and mixed credentials: `401` with the
    // correct `Origin`, `403 csrf-rejected` with a missing or foreign one (steps 2 then 3).
    for (method, uri, body) in &unsafe_ops {
        for (authorization, cookie) in [
            (Some(bearer(&revoked_key)), None),
            (Some(bearer(&unknown_key())), None),
            (Some(bearer(&wrong_secret(&admin_key))), None),
            (Some(bearer(&expired_key)), None),
            (
                Some(bearer(&admin_key)),
                Some(session_cookie(&acme.owner_token)),
            ),
            (
                Some(bearer(&admin_key)),
                Some("__Host-talvoro_portal=anything".to_owned()),
            ),
        ] {
            let good = key_send(
                &app,
                method,
                uri,
                authorization.as_deref(),
                cookie.clone(),
                Some(ORIGIN),
                body.clone(),
            )
            .await;
            assert_problem(&good, 401, "unauthenticated");
            assert_no_set_cookie(&good);
            for origin in [None, Some(FOREIGN_ORIGIN)] {
                let bad = key_send(
                    &app,
                    method,
                    uri,
                    authorization.as_deref(),
                    cookie.clone(),
                    origin,
                    body.clone(),
                )
                .await;
                assert_problem(&bad, 403, "csrf-rejected");
            }
        }
    }
    // The safe team operation has no `Origin` case: the non-authenticating and mixed
    // credentials get `401`.
    for (authorization, cookie) in [
        (Some(bearer(&revoked_key)), None),
        (Some(bearer(&unknown_key())), None),
        (Some(bearer(&wrong_secret(&admin_key))), None),
        (Some(bearer(&expired_key)), None),
        (
            Some(bearer(&admin_key)),
            Some(session_cookie(&acme.owner_token)),
        ),
        (
            Some(bearer(&admin_key)),
            Some("__Host-talvoro_portal=anything".to_owned()),
        ),
    ] {
        let response = key_send(
            &app,
            "GET",
            "/v1/invitations",
            authorization.as_deref(),
            cookie,
            None,
            None,
        )
        .await;
        assert_problem(&response, 401, "unauthenticated");
    }

    // Nothing changed: the member, their memberships (rule 4), the pending invitation,
    // and the mail.
    let memberships_after = {
        let mut tx = testing::tenant_tx(&app.pool, acme.id).await;
        let memberships = repo::memberships::for_user(&mut tx, member).await.unwrap();
        tx.commit().await.unwrap();
        memberships
    };
    assert_eq!(memberships_after, memberships_before);
    let row = user_row(&app, acme.id, member).await;
    assert_eq!(row.display_name, "Test User");
    assert_eq!(row.org_role, OrgRole::Member);
    assert_eq!(row.status, ats_core::auth::UserStatus::Active);
    let invitations = call(
        &app.router,
        "GET",
        "/v1/invitations",
        &acme.owner_token,
        None,
    )
    .await;
    assert_eq!(
        invitations.json()["invitations"].as_array().unwrap().len(),
        1
    );
    assert!(
        mail.sent().is_empty(),
        "no email for a request that does not authenticate"
    );
    let me = common::me(&app.router, &member_token).await;
    assert_eq!(me.status, 200, "{}", me.text);
}

#[tokio::test]
async fn session_routes_refuse_any_authorization_header_after_the_origin_check() {
    let app = AuthApp::new().await;
    let acme = team::org(&app, "acme-session-routes").await;
    let (_, admin_key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let (revoked_id, revoked_key) =
        created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    revoke(&app, &acme.owner_token, &revoked_id).await;
    let (_, expired_key) = expiring(&app, &acme.owner_token).await;
    expire_keys(&app);
    let sign_in_body = || {
        json!({
            "organization_slug": acme.slug,
            "email": OWNER_EMAIL,
            "password": OWNER_PASSWORD,
        })
    };
    let sessions_of = |pool: PgPool, owner: UserId| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions WHERE user_id = $1")
            .bind(owner.as_uuid())
            .fetch_one(&pool)
            .await
            .unwrap()
    };

    // A foreign `Origin` is `403`, whatever the header holds (item 9 (vi)): the valid
    // key and each non-authenticating key of (i).
    for authorization in [
        bearer(&admin_key),
        bearer(&revoked_key),
        bearer(&unknown_key()),
        bearer(&wrong_secret(&admin_key)),
        bearer(&expired_key),
        "Basic abc".to_owned(),
    ] {
        let before = sessions_of(app.pool.clone(), acme.owner).await;
        let response = key_send(
            &app,
            "POST",
            "/v1/auth/sessions",
            Some(&authorization),
            None,
            Some(FOREIGN_ORIGIN),
            Some(sign_in_body()),
        )
        .await;
        assert_problem(&response, 403, "csrf-rejected");
        assert_no_set_cookie(&response);
        assert_eq!(sessions_of(app.pool.clone(), acme.owner).await, before);
    }
    // With the correct `Origin`, any `Authorization` header is `401` before the body is
    // read (item 9 (vii)): no session is created.
    for authorization in [
        bearer(&admin_key),
        bearer(&revoked_key),
        bearer(&unknown_key()),
        bearer(&wrong_secret(&admin_key)),
        bearer(&expired_key),
        "Basic abc".to_owned(),
    ] {
        let before = sessions_of(app.pool.clone(), acme.owner).await;
        let response = key_send(
            &app,
            "POST",
            "/v1/auth/sessions",
            Some(&authorization),
            None,
            Some(ORIGIN),
            Some(sign_in_body()),
        )
        .await;
        assert_problem(&response, 401, "unauthenticated");
        assert_no_set_cookie(&response);
        assert_eq!(sessions_of(app.pool.clone(), acme.owner).await, before);
    }
    // Mixed credentials on sign-in are `401` too (item 9 (iii)): no `Set-Cookie`, no new
    // session for the owner, no user created, and the existing session still valid.
    let users_of = |pool: PgPool, organization: OrganizationId| async move {
        let mut connection = pool.acquire().await.unwrap();
        let mut tx = begin_tenant_transaction(organization, &mut connection).await;
        let count =
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM users WHERE organization_id = $1")
                .bind(organization.as_uuid())
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        tx.commit().await.unwrap();
        count
    };
    let sessions_before = sessions_of(app.pool.clone(), acme.owner).await;
    let users_before = users_of(app.pool.clone(), acme.id).await;
    let response = key_send(
        &app,
        "POST",
        "/v1/auth/sessions",
        Some(&bearer(&admin_key)),
        Some(session_cookie(&acme.owner_token)),
        Some(ORIGIN),
        Some(sign_in_body()),
    )
    .await;
    assert_problem(&response, 401, "unauthenticated");
    assert_no_set_cookie(&response);
    assert_eq!(
        sessions_of(app.pool.clone(), acme.owner).await,
        sessions_before
    );
    assert_eq!(users_of(app.pool.clone(), acme.id).await, users_before);
    let me = common::me(&app.router, &acme.owner_token).await;
    assert_eq!(me.status, 200, "{}", me.text);

    // Sign-out: the header is refused after the `Origin` check, and the session stays.
    for (authorization, origin, status, slug) in [
        (
            bearer(&admin_key),
            Some(FOREIGN_ORIGIN),
            403,
            "csrf-rejected",
        ),
        (bearer(&admin_key), Some(ORIGIN), 401, "unauthenticated"),
        (bearer(&revoked_key), Some(ORIGIN), 401, "unauthenticated"),
        (
            bearer(&revoked_key),
            Some(FOREIGN_ORIGIN),
            403,
            "csrf-rejected",
        ),
        (bearer(&unknown_key()), Some(ORIGIN), 401, "unauthenticated"),
        (
            bearer(&wrong_secret(&admin_key)),
            Some(ORIGIN),
            401,
            "unauthenticated",
        ),
        (bearer(&expired_key), Some(ORIGIN), 401, "unauthenticated"),
        (
            bearer(&unknown_key()),
            Some(FOREIGN_ORIGIN),
            403,
            "csrf-rejected",
        ),
        (
            bearer(&wrong_secret(&admin_key)),
            Some(FOREIGN_ORIGIN),
            403,
            "csrf-rejected",
        ),
        (
            bearer(&expired_key),
            Some(FOREIGN_ORIGIN),
            403,
            "csrf-rejected",
        ),
        ("Basic abc".to_owned(), Some(ORIGIN), 401, "unauthenticated"),
    ] {
        let response = key_send(
            &app,
            "DELETE",
            "/v1/auth/sessions/current",
            Some(&authorization),
            Some(session_cookie(&acme.owner_token)),
            origin,
            None,
        )
        .await;
        assert_problem(&response, status, slug);
        assert_no_set_cookie(&response);
        let me = common::me(&app.router, &acme.owner_token).await;
        assert_eq!(me.status, 200, "{}", me.text);
    }
    // Control: the same password still signs in without a header.
    let signed = common::sign_in(&app.router, &acme.slug, OWNER_EMAIL, OWNER_PASSWORD).await;
    assert_eq!(signed.status, 200, "{}", signed.text);
}

async fn fresh_invitation(app: &AuthApp, acme: &Org, n: u32) -> String {
    let (_, token) = testing::insert_invitation(
        &app.pool,
        acme.id,
        acme.owner,
        &format!("invitee-{n}@acme-accept.example"),
        OrgRole::Member,
        &[],
        common::start_time(),
    )
    .await;
    token.expose().to_owned()
}

#[tokio::test]
async fn invitation_acceptance_refuses_an_authorization_header_after_the_origin_check() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-accept").await;
    let (_, admin_key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let (revoked_id, revoked_key) =
        created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    revoke(&app, &acme.owner_token, &revoked_id).await;
    let (_, expired_key) = expiring(&app, &acme.owner_token).await;
    expire_keys(&app);
    let accept_body = |token: &str| {
        json!({
            "token": token,
            "display_name": "Someone",
            "password": "a long new password",
        })
    };

    // Foreign `Origin`: `403`, and the token is not consumed (item 9 preamble).
    let token = fresh_invitation(&app, &acme, 1).await;
    let refused = key_send(
        &app,
        "POST",
        "/v1/invitations/accept",
        Some(&bearer(&revoked_key)),
        None,
        Some(FOREIGN_ORIGIN),
        Some(accept_body(&token)),
    )
    .await;
    assert_problem(&refused, 403, "csrf-rejected");
    assert_no_set_cookie(&refused);
    let accepted = key_send(
        &app,
        "POST",
        "/v1/invitations/accept",
        None,
        None,
        Some(ORIGIN),
        Some(accept_body(&token)),
    )
    .await;
    assert_eq!(accepted.status, 200, "{}", accepted.text);
    assert!(accepted.headers.contains_key("set-cookie"));

    // Correct `Origin`: a valid key, each non-authenticating key of (i), and a non-Bearer
    // header each get `401`, and the token still works afterwards without a header (vii).
    for (n, authorization) in [
        (2, bearer(&admin_key)),
        (3, bearer(&revoked_key)),
        (4, bearer(&unknown_key())),
        (5, bearer(&wrong_secret(&admin_key))),
        (6, bearer(&expired_key)),
        (7, "Basic abc".to_owned()),
    ] {
        let token = fresh_invitation(&app, &acme, n).await;
        let refused = key_send(
            &app,
            "POST",
            "/v1/invitations/accept",
            Some(&authorization),
            None,
            Some(ORIGIN),
            Some(accept_body(&token)),
        )
        .await;
        assert_problem(&refused, 401, "unauthenticated");
        assert_no_set_cookie(&refused);
        let accepted = key_send(
            &app,
            "POST",
            "/v1/invitations/accept",
            None,
            None,
            Some(ORIGIN),
            Some(accept_body(&token)),
        )
        .await;
        assert_eq!(accepted.status, 200, "{}", accepted.text);
    }
    // A valid key on this public route, with a foreign `Origin` and with none, is `403`
    // (iv): no user is created, no `Set-Cookie` is sent, and each token is still accepted
    // afterwards by a request without the header and with the correct `Origin`.
    for (n, origin) in [(8, Some(FOREIGN_ORIGIN)), (9, None)] {
        let email = format!("invitee-{n}@acme-accept.example");
        let users = |pool: PgPool, email: String, organization: OrganizationId| async move {
            let mut connection = pool.acquire().await.unwrap();
            let mut tx = begin_tenant_transaction(organization, &mut connection).await;
            let count = sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM users WHERE organization_id = $1 AND email = $2",
            )
            .bind(organization.as_uuid())
            .bind(email)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
            count
        };
        let before = users(app.pool.clone(), email.clone(), acme.id).await;
        let token = fresh_invitation(&app, &acme, n).await;
        let refused = key_send(
            &app,
            "POST",
            "/v1/invitations/accept",
            Some(&bearer(&admin_key)),
            None,
            origin,
            Some(accept_body(&token)),
        )
        .await;
        assert_problem(&refused, 403, "csrf-rejected");
        assert_no_set_cookie(&refused);
        assert_eq!(users(app.pool.clone(), email, acme.id).await, before);
        let accepted = key_send(
            &app,
            "POST",
            "/v1/invitations/accept",
            None,
            None,
            Some(ORIGIN),
            Some(accept_body(&token)),
        )
        .await;
        assert_eq!(accepted.status, 200, "{}", accepted.text);
    }

    // (iv) on the password reset confirmation, one fresh user per `Origin` case: no
    // password is changed, no session ends, no `Set-Cookie` is sent, and the token is
    // still accepted afterwards without the header.
    for (n, origin) in [(1, Some(FOREIGN_ORIGIN)), (2, None)] {
        let target = testing::insert_user(
            &app.pool,
            acme.id,
            &format!("reset-target-{n}@acme-accept.example"),
            OrgRole::Member,
            None,
        )
        .await;
        let target_token = session_for(&app.pool, acme.id, target).await;
        let password_hash = |pool: PgPool, user: UserId, organization: OrganizationId| async move {
            let mut connection = pool.acquire().await.unwrap();
            let mut tx = begin_tenant_transaction(organization, &mut connection).await;
            let hash = sqlx::query_scalar::<_, Option<String>>(
                "SELECT password_hash FROM users WHERE id = $1",
            )
            .bind(user.as_uuid())
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
            hash
        };
        let sessions_of = |pool: PgPool, user: UserId| async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions WHERE user_id = $1")
                .bind(user.as_uuid())
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let reset =
            testing::insert_password_reset(&app.pool, acme.id, target, common::start_time()).await;
        let hash_before = password_hash(app.pool.clone(), target, acme.id).await;
        let sessions_before = sessions_of(app.pool.clone(), target).await;
        let refused = key_send(
            &app,
            "POST",
            "/v1/auth/password-reset/confirm",
            Some(&bearer(&admin_key)),
            None,
            origin,
            Some(json!({
                "token": reset.expose(),
                "new_password": "a reset new password",
            })),
        )
        .await;
        assert_problem(&refused, 403, "csrf-rejected");
        assert_no_set_cookie(&refused);
        assert_eq!(
            password_hash(app.pool.clone(), target, acme.id).await,
            hash_before
        );
        assert_eq!(sessions_of(app.pool.clone(), target).await, sessions_before);
        let me = common::me(&app.router, &target_token).await;
        assert_eq!(me.status, 200, "{}", me.text);
        let confirmed = key_send(
            &app,
            "POST",
            "/v1/auth/password-reset/confirm",
            None,
            None,
            Some(ORIGIN),
            Some(json!({
                "token": reset.expose(),
                "new_password": "a reset new password",
            })),
        )
        .await;
        assert_eq!(confirmed.status, 204, "{}", confirmed.text);
        assert_ne!(
            password_hash(app.pool.clone(), target, acme.id).await,
            hash_before
        );
    }
}

#[tokio::test]
async fn other_public_routes_ignore_an_authorization_header() {
    // Item 9 (viii): lookup, password-reset request, and its confirmation answer exactly
    // as without the header — one fresh organization per header variant, so each reset
    // request is the first for its (slug, email) pair.
    let mail = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(mail.clone()).await;
    let variants: Vec<&str> = vec!["revoked", "unknown", "valid", "basic"];
    for (index, label) in variants.iter().enumerate() {
        let slug = format!("acme-public-{index}-{label}");
        let acme = team::org(&app, &slug).await;
        let (key_id, valid_key) =
            created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
        let (revoked_id, revoked_key) =
            created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
        revoke(&app, &acme.owner_token, &revoked_id).await;
        let authorization = match *label {
            "revoked" => bearer(&revoked_key),
            "unknown" => bearer(&unknown_key()),
            "valid" => bearer(&valid_key),
            _ => "Basic abc".to_owned(),
        };

        // Invitation lookup: `200` with the invitation's organization and email.
        let (_, link) = testing::insert_invitation(
            &app.pool,
            acme.id,
            acme.owner,
            &format!("lookup-{index}@example.com"),
            OrgRole::Member,
            &[],
            common::start_time(),
        )
        .await;
        let looked = key_send(
            &app,
            "POST",
            "/v1/invitations/lookup",
            Some(&authorization),
            None,
            Some(ORIGIN),
            Some(json!({ "token": link.expose() })),
        )
        .await;
        assert_eq!(looked.status, 200, "{label}: {}", looked.text);
        assert_eq!(
            looked.json()["email"],
            format!("lookup-{index}@example.com")
        );

        // Password reset request: `202` with one reset email.
        let before = mail.sent().len();
        let requested = key_send(
            &app,
            "POST",
            "/v1/auth/password-reset",
            Some(&authorization),
            None,
            Some(ORIGIN),
            Some(json!({ "organization_slug": slug, "email": OWNER_EMAIL })),
        )
        .await;
        assert_eq!(requested.status, 202, "{label}: {}", requested.text);
        app.background.idle().await;
        assert_eq!(mail.sent().len(), before + 1, "{label}");

        // Confirmation: `204`, the password changed, the user's sessions ended.
        let token = team::recorded_token(&mail, "/auth/reset-password");
        let confirmed = key_send(
            &app,
            "POST",
            "/v1/auth/password-reset/confirm",
            Some(&authorization),
            None,
            Some(ORIGIN),
            Some(json!({ "token": token, "new_password": "a brand new password" })),
        )
        .await;
        assert_eq!(confirmed.status, 204, "{label}: {}", confirmed.text);
        let signed = common::sign_in(&app.router, &slug, OWNER_EMAIL, "a brand new password").await;
        assert_eq!(signed.status, 200, "{label}: {}", signed.text);

        // The valid key was never the principal of any of these requests.
        if *label == "valid" {
            assert_eq!(last_used(&app.pool, acme.id, &key_id).await, None);
        }
    }
}

#[tokio::test]
async fn an_admin_key_gets_403_on_password_change_and_changes_nothing() {
    let app = AuthApp::new().await;
    let acme = team::org(&app, "acme-me-password").await;
    let (_, admin_key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;

    // No cookie and no `Origin`: the key authenticates (step 2 exemption), then `403`.
    let response = key_send(
        &app,
        "POST",
        "/v1/me/password",
        Some(&bearer(&admin_key)),
        None,
        None,
        Some(json!({
            "current_password": OWNER_PASSWORD,
            "new_password": "a different new password",
        })),
    )
    .await;
    assert_problem(&response, 403, "forbidden");

    // The creator still signs in with the old password and not with the new one, and
    // every session of the creator is still valid.
    let signed = common::sign_in(&app.router, &acme.slug, OWNER_EMAIL, OWNER_PASSWORD).await;
    assert_eq!(signed.status, 200, "{}", signed.text);
    let wrong = common::sign_in(
        &app.router,
        &acme.slug,
        OWNER_EMAIL,
        "a different new password",
    )
    .await;
    assert_eq!(wrong.status, 401, "{}", wrong.text);
    let me = common::me(&app.router, &acme.owner_token).await;
    assert_eq!(me.status, 200, "{}", me.text);
}

#[tokio::test]
async fn an_admin_key_gets_403_on_key_and_llm_operations() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-key-403").await;
    let (other_id, other_key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let (_, admin_key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;

    let create = key_send(
        &app,
        "POST",
        "/v1/api-keys",
        Some(&bearer(&admin_key)),
        None,
        None,
        Some(json!({ "name": "Child", "grant": { "role": "admin" } })),
    )
    .await;
    assert_problem(&create, 403, "forbidden");
    let listed = key_send(
        &app,
        "GET",
        "/v1/api-keys",
        Some(&bearer(&admin_key)),
        None,
        None,
        None,
    )
    .await;
    assert_problem(&listed, 403, "forbidden");
    let revoke_other = key_send(
        &app,
        "DELETE",
        &format!("/v1/api-keys/{other_id}"),
        Some(&bearer(&admin_key)),
        None,
        None,
        None,
    )
    .await;
    assert_problem(&revoke_other, 403, "forbidden");
    // Nothing was stored or revoked: the other key still authenticates.
    let me = key_send(
        &app,
        "GET",
        "/v1/me",
        Some(&bearer(&other_key)),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(me.status, 200, "{}", me.text);
    let keys = call(&app.router, "GET", "/v1/api-keys", &acme.owner_token, None).await;
    assert_eq!(keys.json()["api_keys"].as_array().unwrap().len(), 2);

    for (method, body) in [
        ("GET", None),
        (
            "PUT",
            Some(json!({ "provider": "anthropic", "model": "m", "api_key": "sk-test" })),
        ),
        ("DELETE", None),
    ] {
        let response = key_send(
            &app,
            method,
            "/v1/llm-credentials",
            Some(&bearer(&admin_key)),
            None,
            None,
            body,
        )
        .await;
        assert_problem(&response, 403, "forbidden");
    }
}

#[tokio::test]
async fn an_admin_key_without_the_permission_never_waits_on_the_organization_lock() {
    // Item 13 (S8a2 part): while a separate transaction holds the organization lock, an
    // admin key's request answers `403` at once — before that transaction ends.
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-key-lock").await;
    let (target_id, target_key) =
        created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let (_, admin_key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;

    for (method, uri, body) in [
        (
            "POST",
            "/v1/api-keys".to_owned(),
            Some(json!({ "name": "Child", "grant": { "role": "admin" } })),
        ),
        ("DELETE", format!("/v1/api-keys/{target_id}"), None),
    ] {
        let mut tx = testing::tenant_tx(&app.pool, acme.id).await;
        repo::organizations::lock(&mut tx).await.unwrap();
        let response = tokio::time::timeout(
            Duration::from_secs(5),
            key_send(
                &app,
                method,
                &uri,
                Some(&bearer(&admin_key)),
                None,
                Some(ORIGIN),
                body,
            ),
        )
        .await
        .expect("an admin key without api_keys.manage returns while the organization is locked");
        assert_problem(&response, 403, "forbidden");
        tx.commit().await.unwrap();
    }
    let me = key_send(
        &app,
        "GET",
        "/v1/me",
        Some(&bearer(&target_key)),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(me.status, 200, "{}", me.text);
}

#[tokio::test]
async fn a_business_unit_keys_unit_comes_before_every_permission_check() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-unit-key").await;
    let globex = org(&app, "globex-unit-key").await;
    let archived = testing::create_business_unit(&app.pool, acme.id, "Old unit").await;
    testing::set_business_unit_state(&app.pool, archived, true, false).await;

    for role_name in ["recruiter", "hiring_manager", "interviewer"] {
        let (_, key) = created(
            &app,
            &acme.owner_token,
            json!({ "role": role_name, "business_unit_id": acme.unit }),
        )
        .await;
        let authorization = bearer(&key);
        // Another unit of the organization, active or archived: `404` first.
        for unit in [acme.other_unit, archived, globex.unit] {
            for (method, suffix, body) in [
                ("GET", "", None),
                ("PATCH", "", Some(json!({ "name": "Taken Over" }))),
                ("POST", "/archive", None),
                ("POST", "/unarchive", None),
                ("GET", "/members", None),
            ] {
                let uri = format!("/v1/business-units/{unit}{suffix}");
                let response = key_send(
                    &app,
                    method,
                    &uri,
                    Some(&authorization),
                    None,
                    Some(ORIGIN),
                    body.clone(),
                )
                .await;
                assert_problem(&response, 404, "not-found");
            }
            // Job routes naming another unit are `404` before any job permission.
            for (method, suffix, body) in [
                ("GET", "/jobs", None),
                ("POST", "/jobs", Some(json!({ "title": "Taken Over" }))),
                ("GET", &format!("/jobs/{}", uuid::Uuid::new_v4()), None),
                (
                    "PATCH",
                    &format!("/jobs/{}", uuid::Uuid::new_v4()),
                    Some(json!({ "title": "Taken Over" })),
                ),
                (
                    "PUT",
                    &format!("/jobs/{}/openings", uuid::Uuid::new_v4()),
                    Some(json!([{}])),
                ),
            ] {
                let uri = format!("/v1/business-units/{unit}{suffix}");
                let response = key_send(
                    &app,
                    method,
                    &uri,
                    Some(&authorization),
                    None,
                    Some(ORIGIN),
                    body.clone(),
                )
                .await;
                assert_problem(&response, 404, "not-found");
            }
            // Candidate and privacy routes under `BusinessUnitScope` (item 15): list,
            // create, get, update, erasure, export, and the privacy request list and
            // resolve are `404` for another unit before any permission check.
            let candidate = uuid::Uuid::new_v4();
            let privacy_request = uuid::Uuid::new_v4();
            for (method, uri, body) in [
                ("GET", format!("/v1/business-units/{unit}/candidates"), None),
                (
                    "POST",
                    format!("/v1/business-units/{unit}/candidates"),
                    Some(json!({
                        "full_name": "Taken Over",
                        "email": "taken@example.com",
                        "country_code": "BR",
                    })),
                ),
                (
                    "GET",
                    format!("/v1/business-units/{unit}/candidates/{candidate}"),
                    None,
                ),
                (
                    "PATCH",
                    format!("/v1/business-units/{unit}/candidates/{candidate}"),
                    Some(json!({ "full_name": "Taken Over" })),
                ),
                (
                    "POST",
                    format!("/v1/business-units/{unit}/candidates/{candidate}/erasure"),
                    Some(json!({ "confirm": true })),
                ),
                (
                    "POST",
                    format!("/v1/business-units/{unit}/candidates/{candidate}/export"),
                    None,
                ),
                (
                    "GET",
                    format!("/v1/business-units/{unit}/privacy-requests"),
                    None,
                ),
                (
                    "POST",
                    format!("/v1/business-units/{unit}/privacy-requests/{privacy_request}/resolve"),
                    Some(json!({ "resolution": "confirmed", "response": "Taken over" })),
                ),
            ] {
                let response = key_send(
                    &app,
                    method,
                    &uri,
                    Some(&authorization),
                    None,
                    Some(ORIGIN),
                    body,
                )
                .await;
                assert_problem(&response, 404, "not-found");
            }
        }

        // Its own unit: management operations `403` and change nothing; reads succeed.
        let unit_before = {
            let read = call(
                &app.router,
                "GET",
                &format!("/v1/business-units/{}", acme.unit),
                &acme.owner_token,
                None,
            )
            .await;
            assert_eq!(read.status, 200, "{}", read.text);
            let unit = read.json();
            (
                unit["name"].as_str().unwrap().to_owned(),
                unit["archived"].as_bool().unwrap(),
            )
        };
        let patch = key_send(
            &app,
            "PATCH",
            &format!("/v1/business-units/{}", acme.unit),
            Some(&authorization),
            None,
            Some(ORIGIN),
            Some(json!({ "name": "Taken Over" })),
        )
        .await;
        assert_problem(&patch, 403, "forbidden");
        for suffix in ["/archive", "/unarchive"] {
            let response = key_send(
                &app,
                "POST",
                &format!("/v1/business-units/{}{suffix}", acme.unit),
                Some(&authorization),
                None,
                Some(ORIGIN),
                None,
            )
            .await;
            assert_problem(&response, 403, "forbidden");
        }
        // The refused `PATCH`, archive and unarchive changed nothing.
        let unit_after = {
            let read = call(
                &app.router,
                "GET",
                &format!("/v1/business-units/{}", acme.unit),
                &acme.owner_token,
                None,
            )
            .await;
            assert_eq!(read.status, 200, "{}", read.text);
            let unit = read.json();
            (
                unit["name"].as_str().unwrap().to_owned(),
                unit["archived"].as_bool().unwrap(),
            )
        };
        assert_eq!(unit_after, unit_before, "{role_name}");
        let read = key_send(
            &app,
            "GET",
            &format!("/v1/business-units/{}", acme.unit),
            Some(&authorization),
            None,
            None,
            None,
        )
        .await;
        assert_eq!(read.status, 200, "{}", read.text);
        let members = key_send(
            &app,
            "GET",
            &format!("/v1/business-units/{}/members", acme.unit),
            Some(&authorization),
            None,
            None,
            None,
        )
        .await;
        assert_eq!(members.status, 200, "{}", members.text);

        // The list names only the key's unit.
        let list = key_send(
            &app,
            "GET",
            "/v1/business-units",
            Some(&authorization),
            None,
            None,
            None,
        )
        .await;
        assert_eq!(list.status, 200, "{}", list.text);
        let listed: Vec<String> = list.json()["business_units"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(listed, vec![acme.unit.to_string()], "{role_name}");

        // Jobs in its own unit (ATS-003 S1 via the key): reads for every role it holds,
        // management only for a recruiter.
        let jobs = key_send(
            &app,
            "GET",
            &format!("/v1/business-units/{}/jobs", acme.unit),
            Some(&authorization),
            None,
            None,
            None,
        )
        .await;
        assert_eq!(jobs.status, 200, "{role_name}: {}", jobs.text);
        let create_job = key_send(
            &app,
            "POST",
            &format!("/v1/business-units/{}/jobs", acme.unit),
            Some(&authorization),
            None,
            Some(ORIGIN),
            Some(json!({ "title": format!("Job by {role_name}") })),
        )
        .await;
        if role_name == "recruiter" {
            assert_eq!(create_job.status, 201, "{}", create_job.text);
        } else {
            assert_problem(&create_job, 403, "forbidden");
        }
    }

    // A user's answers are unchanged: a member naming another unit gets `403`.
    let member = testing::insert_user(
        &app.pool,
        acme.id,
        "member@acme-unit-key.example",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        acme.id,
        member,
        acme.unit,
        BusinessUnitRole::Recruiter,
    )
    .await;
    let member_token = session_for(&app.pool, acme.id, member).await;
    let response = call(
        &app.router,
        "GET",
        &format!("/v1/business-units/{}", acme.other_unit),
        &member_token,
        None,
    )
    .await;
    assert_problem(&response, 403, "forbidden");
}

#[tokio::test]
async fn a_stored_grant_outside_the_contract_gets_401() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-stored-grant").await;

    // Writes a key row directly, as another build or by hand could.
    async fn stored_key(
        app: &AuthApp,
        acme: &Org,
        name: &str,
        grant: ApiKeyGrant,
        rewrite: Option<(&str, Option<BusinessUnitId>)>,
    ) -> (String, String) {
        let token = ApiKeyToken::generate();
        let exposed = token.expose().to_owned();
        let id = ApiKeyId::new();
        let mut tx = testing::tenant_tx(&app.pool, acme.id).await;
        repo::api_keys::create(
            &mut tx,
            &ats_core::repo::api_keys::NewApiKey {
                id,
                token: &token,
                name,
                grant,
                created_by: acme.owner,
                now: common::start_time(),
                expires_at: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        if let Some((role, unit)) = rewrite {
            let mut connection = app.pool.acquire().await.unwrap();
            let mut tx = begin_tenant_transaction(acme.id, &mut connection).await;
            let updated = sqlx::query(
                "UPDATE api_keys SET grant_role = $3, business_unit_id = $4 \
                 WHERE organization_id = $1 AND id = $2",
            )
            .bind(acme.id.as_uuid())
            .bind(id.as_uuid())
            .bind(role)
            .bind(unit.map(|u: BusinessUnitId| u.as_uuid()))
            .execute(&mut *tx)
            .await
            .unwrap();
            assert_eq!(updated.rows_affected(), 1, "rewrite grant for {id}");
            tx.commit().await.unwrap();
        }
        (id.to_string(), exposed)
    }

    let cases: Vec<(&str, (String, String))> = vec![
        (
            "client_reviewer",
            stored_key(
                &app,
                &acme,
                "Reviewer grant",
                ApiKeyGrant::BusinessUnit {
                    business_unit_id: acme.unit,
                    role: BusinessUnitRole::ClientReviewer,
                },
                None,
            )
            .await,
        ),
        (
            "recruiter without unit",
            stored_key(
                &app,
                &acme,
                "Unit role without a unit",
                ApiKeyGrant::BusinessUnit {
                    business_unit_id: acme.unit,
                    role: BusinessUnitRole::Recruiter,
                },
                Some(("recruiter", None)),
            )
            .await,
        ),
        (
            "admin with unit",
            stored_key(
                &app,
                &acme,
                "Admin with a unit",
                ApiKeyGrant::OrganizationAdmin,
                Some(("admin", Some(acme.unit))),
            )
            .await,
        ),
    ];
    for (label, (_, key)) in &cases {
        let response = key_send(
            &app,
            "GET",
            "/v1/users",
            Some(&bearer(key)),
            None,
            None,
            None,
        )
        .await;
        assert_eq!(response.status, 401, "{label}: {}", response.text);
        assert_problem(&response, 401, "unauthenticated");
    }
    // Control: a valid grant gets `200` on the same path in the same build.
    let (_, control) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let response = key_send(
        &app,
        "GET",
        "/v1/users",
        Some(&bearer(&control)),
        None,
        None,
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
}

#[tokio::test]
async fn last_used_at_writes_once_a_minute_and_never_before_acceptance() {
    let app = AuthApp::new().await;
    sqlx::raw_sql(
        "CREATE TABLE key_use_counts (api_key_id uuid PRIMARY KEY, updates integer NOT NULL);
        CREATE FUNCTION count_key_use() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            INSERT INTO key_use_counts VALUES (NEW.id, 1)
            ON CONFLICT (api_key_id) DO UPDATE SET updates = key_use_counts.updates + 1;
            RETURN NEW;
        END;
        $$;
        CREATE TRIGGER count_key_use AFTER UPDATE OF last_used_at ON api_keys
        FOR EACH ROW EXECUTE FUNCTION count_key_use();",
    )
    .execute(&app.pool)
    .await
    .unwrap();
    let acme = org(&app, "acme-last-used").await;
    let (id, key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let start = common::start_time();
    let uses = |id: String| {
        let pool = app.pool.clone();
        async move {
            sqlx::query_scalar::<_, i32>("SELECT updates FROM key_use_counts WHERE api_key_id = $1")
                .bind(id.parse::<uuid::Uuid>().unwrap())
                .fetch_optional(&pool)
                .await
                .unwrap()
                .unwrap_or(0)
        }
    };

    // First use sets it; a second use in the same minute writes nothing.
    let first = key_send(&app, "GET", "/v1/me", Some(&bearer(&key)), None, None, None).await;
    assert_eq!(first.status, 200, "{}", first.text);
    assert_eq!(last_used(&app.pool, acme.id, &id).await, Some(start));
    assert_eq!(uses(id.clone()).await, 1);
    app.clock.advance(Duration::from_secs(30));
    let second = key_send(&app, "GET", "/v1/me", Some(&bearer(&key)), None, None, None).await;
    assert_eq!(second.status, 200, "{}", second.text);
    assert_eq!(last_used(&app.pool, acme.id, &id).await, Some(start));
    assert_eq!(uses(id.clone()).await, 1);
    // Due again one minute after the stored value: exactly one forward write.
    app.clock.advance(Duration::from_secs(31));
    let due_at = app.clock.now();
    let third = key_send(&app, "GET", "/v1/me", Some(&bearer(&key)), None, None, None).await;
    assert_eq!(third.status, 200, "{}", third.text);
    assert_eq!(last_used(&app.pool, acme.id, &id).await, Some(due_at));
    assert_eq!(uses(id.clone()).await, 2);

    // Concurrent uses in one due window: exactly one write, forward to the window's time.
    set_last_used(&app.pool, acme.id, &id, start).await;
    sqlx::query("DELETE FROM key_use_counts")
        .execute(&app.pool)
        .await
        .unwrap();
    let mut handles = Vec::new();
    for _ in 0..8 {
        let router = app.router.clone();
        let authorization = bearer(&key);
        handles.push(tokio::spawn(async move {
            send_on(
                &router,
                "GET",
                "/v1/me",
                Some(&authorization),
                None,
                None,
                None,
            )
            .await
        }));
    }
    for handle in handles {
        assert_eq!(handle.await.unwrap().status, 200);
    }
    assert_eq!(last_used(&app.pool, acme.id, &id).await, Some(due_at));
    assert_eq!(uses(id.clone()).await, 1);

    // A never-used key under the same contention: one write in its first window.
    let (fresh_id, fresh_key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let mut handles = Vec::new();
    for _ in 0..8 {
        let router = app.router.clone();
        let authorization = bearer(&fresh_key);
        handles.push(tokio::spawn(async move {
            send_on(
                &router,
                "GET",
                "/v1/me",
                Some(&authorization),
                None,
                None,
                None,
            )
            .await
        }));
    }
    for handle in handles {
        assert_eq!(handle.await.unwrap().status, 200);
    }
    assert_eq!(last_used(&app.pool, acme.id, &fresh_id).await, Some(due_at));
    assert_eq!(uses(fresh_id).await, 1);

    // No write before acceptance: an `Origin` rejection, a mixed-credentials `401`, and
    // a public route that ignores the header all leave a due key untouched.
    set_last_used(
        &app.pool,
        acme.id,
        &id,
        due_at - SignedDuration::from_secs(120),
    )
    .await;
    sqlx::query("DELETE FROM key_use_counts")
        .execute(&app.pool)
        .await
        .unwrap();
    let stored = last_used(&app.pool, acme.id, &id).await;
    // A valid key with a Veytor cookie is not the accepted principal, so the `Origin`
    // check applies in full (a valid key alone on this route would skip it).
    let rejected = key_send(
        &app,
        "POST",
        "/v1/business-units",
        Some(&bearer(&key)),
        Some("__Host-talvoro_portal=anything".to_owned()),
        Some(FOREIGN_ORIGIN),
        Some(json!({ "name": "Nope", "country_code": "BR" })),
    )
    .await;
    assert_problem(&rejected, 403, "csrf-rejected");
    let mixed = key_send(
        &app,
        "POST",
        "/v1/business-units",
        Some(&bearer(&key)),
        Some(session_cookie(&acme.owner_token)),
        Some(ORIGIN),
        Some(json!({ "name": "Nope", "country_code": "BR" })),
    )
    .await;
    assert_problem(&mixed, 401, "unauthenticated");
    let looked = key_send(
        &app,
        "POST",
        "/v1/invitations/lookup",
        Some(&bearer(&key)),
        None,
        Some(ORIGIN),
        Some(json!({ "token": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA" })),
    )
    .await;
    assert_eq!(looked.status, 400, "{}", looked.text);

    // No write before acceptance (item 11), one case each: `POST /v1/invitations/accept`
    // with a foreign `Origin` is `403 csrf-rejected`...
    let accept_token = fresh_invitation(&app, &acme, 41).await;
    let refused = key_send(
        &app,
        "POST",
        "/v1/invitations/accept",
        Some(&bearer(&key)),
        None,
        Some(FOREIGN_ORIGIN),
        Some(json!({
            "token": accept_token,
            "display_name": "Nope",
            "password": "a long new password",
        })),
    )
    .await;
    assert_problem(&refused, 403, "csrf-rejected");
    // ...a valid session cookie with a foreign `Origin` on `POST /v1/business-units`...
    let refused = key_send(
        &app,
        "POST",
        "/v1/business-units",
        Some(&bearer(&key)),
        Some(session_cookie(&acme.owner_token)),
        Some(FOREIGN_ORIGIN),
        Some(json!({ "name": "Nope", "country_code": "BR" })),
    )
    .await;
    assert_problem(&refused, 403, "csrf-rejected");
    // ...the portal cookie with the correct `Origin` (item 9 (v), on the §7.6 route)...
    let refused = key_send(
        &app,
        "POST",
        "/v1/business-units",
        Some(&bearer(&key)),
        Some("__Host-talvoro_portal=anything".to_owned()),
        Some(ORIGIN),
        Some(json!({ "name": "Nope", "country_code": "BR" })),
    )
    .await;
    assert_problem(&refused, 401, "unauthenticated");
    // ...and each `401` of items 9 (vii) and (iii) with the correct `Origin`: the session
    // routes and the acceptance, with a valid key alone and mixed with the session cookie.
    let sign_in = json!({
        "organization_slug": "acme-last-used",
        "email": "owner@acme-last-used.example",
        "password": "a long new password",
    });
    for (index, cookie) in [None, Some(session_cookie(&acme.owner_token))]
        .into_iter()
        .enumerate()
    {
        let refused = key_send(
            &app,
            "POST",
            "/v1/auth/sessions",
            Some(&bearer(&key)),
            cookie.clone(),
            Some(ORIGIN),
            Some(sign_in.clone()),
        )
        .await;
        assert_problem(&refused, 401, "unauthenticated");
        let refused = key_send(
            &app,
            "DELETE",
            "/v1/auth/sessions/current",
            Some(&bearer(&key)),
            cookie.clone(),
            Some(ORIGIN),
            None,
        )
        .await;
        assert_problem(&refused, 401, "unauthenticated");
        // Mixed credentials on acceptance (item 9 (iii)): no `Set-Cookie`, no new
        // session for the owner, no user created, the existing session still valid,
        // and the token still accepted afterwards without the header.
        let email = format!("invitee-{}@acme-accept.example", 42 + index);
        let users_of = |pool: PgPool, email: String, organization: OrganizationId| async move {
            let mut connection = pool.acquire().await.unwrap();
            let mut tx = begin_tenant_transaction(organization, &mut connection).await;
            let count = sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM users WHERE organization_id = $1 AND email = $2",
            )
            .bind(organization.as_uuid())
            .bind(email)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
            count
        };
        let sessions_of = |pool: PgPool, owner: UserId| async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions WHERE user_id = $1")
                .bind(owner.as_uuid())
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        let sessions_before = sessions_of(app.pool.clone(), acme.owner).await;
        let users_before = users_of(app.pool.clone(), email.clone(), acme.id).await;
        let token = fresh_invitation(&app, &acme, 42 + index as u32).await;
        let refused = key_send(
            &app,
            "POST",
            "/v1/invitations/accept",
            Some(&bearer(&key)),
            cookie,
            Some(ORIGIN),
            Some(json!({
                "token": token.clone(),
                "display_name": "Nope",
                "password": "a long new password",
            })),
        )
        .await;
        assert_problem(&refused, 401, "unauthenticated");
        assert_no_set_cookie(&refused);
        assert_eq!(
            sessions_of(app.pool.clone(), acme.owner).await,
            sessions_before
        );
        assert_eq!(
            users_of(app.pool.clone(), email, acme.id).await,
            users_before
        );
        let me = common::me(&app.router, &acme.owner_token).await;
        assert_eq!(me.status, 200, "{}", me.text);
        let accepted = key_send(
            &app,
            "POST",
            "/v1/invitations/accept",
            None,
            None,
            Some(ORIGIN),
            Some(json!({
                "token": token,
                "display_name": "Nope",
                "password": "a long new password",
            })),
        )
        .await;
        assert_eq!(accepted.status, 200, "{}", accepted.text);
    }
    assert_eq!(last_used(&app.pool, acme.id, &id).await, stored);
    assert_eq!(uses(id).await, 0);
}

#[tokio::test]
async fn logs_of_a_key_authenticated_request_never_contain_the_secret() {
    let app = AuthApp::new().await;
    let logs = common::CapturedLogs::default();
    // The handler can run on a thread the thread-local subscriber does not cover; the
    // process-wide default captures its events too. It is set before `install`, which would
    // otherwise make its own sink the process-wide default.
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish(),
    )
    .expect("one global subscriber");
    let _guard = logs.install();
    let acme = org(&app, "acme-bearer-logs").await;
    let before = logs.contents().len();
    let (_, key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let me = key_send(&app, "GET", "/v1/me", Some(&bearer(&key)), None, None, None).await;
    assert_eq!(me.status, 200, "{}", me.text);
    let made = key_send(
        &app,
        "POST",
        "/v1/business-units",
        Some(&bearer(&key)),
        None,
        None,
        Some(json!({ "name": "Logged unit", "country_code": "BR" })),
    )
    .await;
    assert_eq!(made.status, 201, "{}", made.text);
    // Proves the capture still reaches threads other than this one.
    std::thread::spawn(|| tracing::info!("off-thread capture probe"))
        .join()
        .expect("probe thread");
    let events = &logs.contents()[before..];
    assert!(
        events.contains("off-thread capture probe"),
        "events from other threads are not captured: {events}"
    );
    // Positive check: the window proves capture saw the key creation event, so the
    // negative assertions below are not vacuous.
    assert!(
        events.contains("event=\"api_key.created\""),
        "no api_key.created event captured: {events}"
    );
    assert!(!events.contains(&key), "the full key in a log: {events}");
    assert!(
        !events.contains(&key[21..]),
        "the secret in a log: {events}"
    );
}

fn router_with_lock_timeout(app: &AuthApp, lock_timeout: Duration) -> Router {
    let state = AppState::new(app.pool.clone(), ats_core::testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            sessions: ats_core::auth::SessionSettings::default(),
            trusted_proxies: Vec::new(),
        })
        .with_lock_timeout(lock_timeout);
    ats_api::app::router(state, LayerConfig::default())
}

async fn session_times(
    pool: &PgPool,
    organization: OrganizationId,
    session_id: ats_core::ids::SessionId,
) -> ats_core::repo::sessions::SessionTimes {
    let mut tx = testing::tenant_tx(pool, organization).await;
    let times = repo::sessions::lock_times(&mut tx, session_id)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    times
}

#[tokio::test]
async fn a_guarded_session_write_held_past_expiry_changes_nothing() {
    // Item 11 (guarded session activity write, case (i)).
    let app = AuthApp::new().await;
    let router = router_with_lock_timeout(&app, Duration::from_secs(30));
    let acme = org(&app, "acme-guarded-session").await;
    let start = common::start_time();
    let token = testing::insert_session(&app.pool, acme.id, acme.owner, start).await;
    let session = sessions::resolve(&app.pool, &token, start)
        .await
        .unwrap()
        .unwrap()
        .0;
    let initial = session_times(&app.pool, acme.id, session.session_id()).await;
    // Make the extension due (over a minute after the last activity), then hold the
    // session row so the deferred write waits on it.
    app.clock.set(start + SignedDuration::from_secs(120));
    let mut blocker = testing::tenant_tx(&app.pool, acme.id).await;
    repo::sessions::lock_times(&mut blocker, session.session_id())
        .await
        .unwrap()
        .unwrap();
    let pid = testing::backend_pid(&mut blocker).await;
    let cookie = session_cookie(token.cookie_value());
    let held_router = router.clone();
    let held = tokio::spawn(async move {
        send_on(
            &held_router,
            "GET",
            "/v1/me",
            None,
            Some(cookie),
            None,
            None,
        )
        .await
    });
    tokio::time::timeout(
        Duration::from_secs(10),
        testing::until_someone_waits_on(&app.pool, pid),
    )
    .await
    .expect("the deferred activity write waits on the held session row");

    // The clock passes the idle expiry: a fresh request is `401`...
    app.clock.set(initial.idle_expires_at);
    let fresh = send_on(
        &router,
        "GET",
        "/v1/me",
        None,
        Some(session_cookie(token.cookie_value())),
        None,
        None,
    )
    .await;
    assert_problem(&fresh, 401, "unauthenticated");
    // ...and releasing the held write changes nothing: it re-reads the clock after the
    // lock and finds the session expired.
    blocker.commit().await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(10), held)
        .await
        .expect("the held request completes after release")
        .unwrap();
    assert_eq!(
        session_times(&app.pool, acme.id, session.session_id()).await,
        initial
    );
}

#[tokio::test]
async fn guarded_session_writes_never_move_the_times_backwards() {
    // Item 11 (guarded session activity write, case (ii)): two due writes at two
    // different times are both held behind the row lock, the later request's write
    // queued first and the earlier one's second, each reading its own time. Releasing
    // the blocker runs the later write first, so the stored times are the later
    // request's and a backward write by the earlier one would be visible.
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-guarded-order").await;
    let start = common::start_time();
    let token = testing::insert_session(&app.pool, acme.id, acme.owner, start).await;
    let session = sessions::resolve(&app.pool, &token, start)
        .await
        .unwrap()
        .unwrap()
        .0;
    let earlier = start + SignedDuration::from_secs(120);
    let later = start + SignedDuration::from_secs(240);

    let mut blocker = testing::tenant_tx(&app.pool, acme.id).await;
    repo::sessions::lock_times(&mut blocker, session.session_id())
        .await
        .unwrap()
        .unwrap();
    let pid = testing::backend_pid(&mut blocker).await;
    // First held write: the later request, reading its own later time.
    let later_clock = ManualClock::new(later);
    let pool = app.pool.clone();
    let principal = session.clone();
    let held_later = tokio::spawn(async move {
        sessions::extend_guarded(
            &pool,
            &principal,
            &later_clock,
            &ats_core::auth::SessionSettings::default(),
            Duration::from_secs(30),
        )
        .await
    });
    tokio::time::timeout(
        Duration::from_secs(10),
        testing::until_someone_waits_on(&app.pool, pid),
    )
    .await
    .expect("the later deferred write waits on the held row");
    // Second held write: the earlier request, reading its own earlier time, queued
    // behind the later one on the same held row.
    let earlier_clock = ManualClock::new(earlier);
    let pool = app.pool.clone();
    let principal = session.clone();
    let held_earlier = tokio::spawn(async move {
        sessions::extend_guarded(
            &pool,
            &principal,
            &earlier_clock,
            &ats_core::auth::SessionSettings::default(),
            Duration::from_secs(30),
        )
        .await
    });
    tokio::time::timeout(
        Duration::from_secs(10),
        testing::until_waiters_on(&app.pool, pid, 2),
    )
    .await
    .expect("the earlier deferred write waits behind the later one on the held row");
    // Releasing the blocker runs the later write first; the earlier write then re-reads
    // the stored times under the lock, is not due against them, and writes nothing.
    blocker.commit().await.unwrap();
    let extension = tokio::time::timeout(Duration::from_secs(10), held_later)
        .await
        .expect("the later held write completes after release")
        .unwrap()
        .unwrap();
    assert_eq!(extension, sessions::Extension::Extended);
    let extension = tokio::time::timeout(Duration::from_secs(10), held_earlier)
        .await
        .expect("the earlier held write completes after release")
        .unwrap()
        .unwrap();
    assert_eq!(extension, sessions::Extension::NotDue);
    let times = session_times(&app.pool, acme.id, session.session_id()).await;
    assert_eq!(times.last_seen_at, later);
    assert_eq!(
        times.idle_expires_at,
        later + SignedDuration::from_secs(12 * 3600)
    );

    // The repository write itself moves each time only forward, whatever the caller
    // passes: writing the earlier times over the stored ones changes nothing.
    let mut tx = testing::tenant_tx(&app.pool, acme.id).await;
    repo::sessions::lock_times(&mut tx, session.session_id())
        .await
        .unwrap()
        .unwrap();
    repo::sessions::extend_forward(
        &mut tx,
        session.session_id(),
        earlier,
        earlier + SignedDuration::from_secs(12 * 3600),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        session_times(&app.pool, acme.id, session.session_id()).await,
        times
    );
}

/// S8a3 item 9 (i)/(iii) and item 11 on `POST /v1/invitations` as written: nothing is stored,
/// nothing is sent, and no use of the key is recorded.
#[tokio::test]
async fn invitation_issuance_refuses_the_credentials_the_origin_rules_refuse() {
    let mail = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(mail.clone()).await;
    let acme = org(&app, "acme-invite-origin").await;
    let address = "origin@acme-invite-origin.example";
    let (valid_id, valid) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let (expired_id, expired) = expiring(&app, &acme.owner_token).await;
    let body = || json!({ "email": address, "org_role": "member", "memberships": [] });
    let pending = |app: &AuthApp, token: String| {
        let router = app.router.clone();
        async move {
            let listed = call(&router, "GET", "/v1/invitations", &token, None).await;
            assert_eq!(listed.status, 200, "{}", listed.text);
            listed.json()["invitations"].as_array().unwrap().len()
        }
    };

    // An expired key, with a foreign, a missing, and the public `Origin`.
    expire_keys(&app);
    let owner_session = acme.owner_token.clone();
    let expired_before = last_used(&app.pool, acme.id, &expired_id).await;
    for (origin, status, slug) in [
        (Some(FOREIGN_ORIGIN), 403, "csrf-rejected"),
        (None, 403, "csrf-rejected"),
        (Some(ORIGIN), 401, "unauthenticated"),
    ] {
        let response = key_send(
            &app,
            "POST",
            "/v1/invitations",
            Some(&bearer(&expired)),
            None,
            origin,
            Some(body()),
        )
        .await;
        assert_problem(&response, status, slug);
        assert_no_set_cookie(&response);
    }
    assert_eq!(pending(&app, owner_session.clone()).await, 0);
    assert!(mail.sent().is_empty(), "no email for a refused key");
    assert_eq!(
        last_used(&app.pool, acme.id, &expired_id).await,
        expired_before
    );

    // A valid key beside another credential is not the accepted principal: a portal cookie
    // with a foreign `Origin` is `403`, a session cookie with the public `Origin` is `401`.
    let used_before = last_used(&app.pool, acme.id, &valid_id).await;
    let portal = key_send(
        &app,
        "POST",
        "/v1/invitations",
        Some(&bearer(&valid)),
        Some("__Host-talvoro_portal=anything".to_owned()),
        Some(FOREIGN_ORIGIN),
        Some(body()),
    )
    .await;
    assert_problem(&portal, 403, "csrf-rejected");
    let mixed = key_send(
        &app,
        "POST",
        "/v1/invitations",
        Some(&bearer(&valid)),
        Some(session_cookie(&acme.owner_token)),
        Some(ORIGIN),
        Some(body()),
    )
    .await;
    assert_problem(&mixed, 401, "unauthenticated");
    assert_no_set_cookie(&mixed);
    assert_eq!(pending(&app, owner_session).await, 0);
    assert!(mail.sent().is_empty(), "no email for mixed credentials");
    assert_eq!(last_used(&app.pool, acme.id, &valid_id).await, used_before);

    // Control: the valid key alone, with no `Origin`, issues the invitation and records its use.
    let sent = key_send(
        &app,
        "POST",
        "/v1/invitations",
        Some(&bearer(&valid)),
        None,
        None,
        Some(body()),
    )
    .await;
    assert_eq!(sent.status, 201, "{}", sent.text);
    assert_eq!(mail.sent().len(), 1);
}

/// A key lookup that fails says nothing about the key, so it is not answered as a request
/// without one: a valid key with no `Origin` gets a retryable `503`, not `403`. A request the
/// lookup decides, or needs no lookup, is refused as before.
#[tokio::test]
async fn a_failed_key_lookup_answers_503_before_the_origin_check() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let (_, key) = created(&app, &acme.owner_token, json!({ "role": "admin" })).await;
    let write = async |authorization: Option<&str>, origin: Option<&str>| {
        key_send(
            &app,
            "POST",
            "/v1/business-units",
            authorization,
            None,
            origin,
            Some(json!({ "name": "After the outage" })),
        )
        .await
    };

    let unknown = bearer(&unknown_key());
    assert_problem(&write(Some(&unknown), None).await, 403, "csrf-rejected");
    assert_problem(
        &write(None, Some(FOREIGN_ORIGIN)).await,
        403,
        "csrf-rejected",
    );

    app.pool.close().await;

    let valid = bearer(&key);
    assert_problem(&write(Some(&valid), None).await, 503, "service-unavailable");
    assert_problem(
        &write(None, Some(FOREIGN_ORIGIN)).await,
        403,
        "csrf-rejected",
    );
}
