//! MCP keys and the `/mcp` endpoint (MCP spec §6, §7.2 to §7.4; ADR 0020 B1, B2, B6).

mod common;

use std::sync::{Arc, mpsc};
use std::time::Duration;

use ats_core::auth::OrgRole;
use ats_core::auth::password::PasswordHasher;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::email::RecordingEmailSender;
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::repo;
use ats_core::testing;
use proptest::prelude::*;
use serde_json::{Value, json};

use common::held::HeldVerification;
use common::mcp::{
    PASSWORD, create_key, in_days, message, new_key, request, tool, with_key, with_session,
};
use common::{AuthApp, ORIGIN, call, send, session_for};

struct Org {
    id: OrganizationId,
    unit: BusinessUnitId,
    other_unit: BusinessUnitId,
    owner: UserId,
    session: String,
}

async fn user(app: &AuthApp, org: OrganizationId, email: &str, role: OrgRole) -> (UserId, String) {
    let hash = app.passwords.hash(PASSWORD).unwrap();
    let id = testing::insert_user(&app.pool, org, email, role, Some(&hash)).await;
    (id, session_for(&app.pool, org, id).await)
}

async fn org(app: &AuthApp, slug: &str) -> Org {
    let (id, unit) = testing::create_organization(&app.pool, slug).await;
    let other_unit = testing::create_business_unit(&app.pool, id, "Other unit").await;
    let (owner, session) = user(app, id, &format!("owner@{slug}.example"), OrgRole::Owner).await;
    Org {
        id,
        unit,
        other_unit,
        owner,
        session,
    }
}

/// A member with `role` in `unit`, with a session.
async fn member(app: &AuthApp, org: &Org, role: BusinessUnitRole) -> (UserId, String) {
    let email = format!("{}-{}@member.example", role.as_str(), uuid::Uuid::new_v4());
    let (id, session) = user(app, org.id, &email, OrgRole::Member).await;
    testing::insert_membership(&app.pool, org.id, id, org.unit, role).await;
    (id, session)
}

async fn ping(app: &AuthApp, key: &str) -> u16 {
    with_key(app, key, &message("ping", json!({})))
        .await
        .status
        .as_u16()
}

async fn rows(app: &AuthApp, table: &str) -> Vec<String> {
    testing::snapshot(&app.pool, table).await
}

async fn unrevoked_keys(app: &AuthApp) -> usize {
    rows(app, "api_keys")
        .await
        .iter()
        .filter(|row| row.contains("\"revoked_at\": null"))
        .count()
}

/// A key creation with `session`, stopped after it verified the password and before its write.
struct HeldCreation {
    release: mpsc::Sender<()>,
    task: tokio::task::JoinHandle<common::TestResponse>,
}

impl HeldCreation {
    async fn start(app: &AuthApp, session: String) -> Self {
        Self::start_expiring(app, session, in_days(app, 30)).await
    }

    async fn start_expiring(app: &AuthApp, session: String, expires_at: String) -> Self {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let router = ats_api::app::router(
            common::state(app.pool.clone())
                .with_clock(app.clock.clone())
                .with_auth(ats_api::app::AuthConfig {
                    public_origin: Some(ORIGIN.to_owned()),
                    ..ats_api::app::AuthConfig::default()
                })
                .with_passwords(Arc::new(HeldVerification::new(reached_tx, release_rx))),
            ats_api::app::LayerConfig::default(),
        );
        let body = json!({
            "name": "raced",
            "expires_at": expires_at,
            "current_password": PASSWORD,
        });
        let task = tokio::spawn(async move {
            call(&router, "POST", "/v1/me/mcp-keys", &session, Some(body)).await
        });
        tokio::task::spawn_blocking(move || reached_rx.recv())
            .await
            .unwrap()
            .expect("the creation verified the password");
        Self { release, task }
    }

    async fn finish(self) -> common::TestResponse {
        self.release.send(()).unwrap();
        self.task.await.unwrap()
    }
}

/// As many attempts as the account's sign-in limit allows failures.
const ATTEMPTS: usize = 5;

/// The status of a sign-in as `acme`'s owner with the correct password.
async fn owner_sign_in(app: &AuthApp, slug: &str) -> u16 {
    let email = format!("owner@{slug}.example");
    common::sign_in(&app.router, slug, &email, PASSWORD)
        .await
        .status
        .as_u16()
}

#[tokio::test]
async fn a_correct_password_refused_at_the_key_limit_is_not_a_failed_sign_in() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-limit-throttle").await;
    for _ in 0..5 {
        new_key(&app, &acme.session).await;
    }
    for _ in 0..ATTEMPTS {
        let refused = create_key(&app, &acme.session, "one too many").await;
        assert_eq!(refused.status, 409, "{}", refused.text);
        assert_eq!(refused.json()["code"], "mcp_keys.limit");
    }
    assert_eq!(owner_sign_in(&app, "acme-limit-throttle").await, 200);
}

/// The expiry passes between the request's validation and the write, which refuses it.
#[tokio::test]
async fn a_correct_password_refused_for_a_late_expiry_is_not_a_failed_sign_in() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-expiry-throttle").await;
    for _ in 0..ATTEMPTS {
        let expires_at = (ats_core::ai::Clock::now(app.clock.as_ref())
            + jiff::SignedDuration::from_secs(1))
        .to_string();
        let held = HeldCreation::start_expiring(&app, acme.session.clone(), expires_at).await;
        app.clock.advance(Duration::from_secs(2));
        let refused = held.finish().await;
        assert_eq!(refused.status, 422, "{}", refused.text);
        assert_eq!(refused.json()["errors"][0]["code"], "expires_at.in_past");
    }
    assert_eq!(owner_sign_in(&app, "acme-expiry-throttle").await, 200);
}

#[tokio::test]
async fn a_correct_password_refused_by_a_lock_timeout_is_not_a_failed_sign_in() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-lock-throttle").await;
    let router = ats_api::app::router(
        common::state(app.pool.clone())
            .with_clock(app.clock.clone())
            .with_auth(ats_api::app::AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                ..ats_api::app::AuthConfig::default()
            })
            .with_passwords(app.passwords.clone())
            .with_lock_timeout(Duration::from_millis(200)),
        ats_api::app::LayerConfig::default(),
    );
    let mut blocker = testing::tenant_tx(&app.pool, acme.id).await;
    repo::organizations::lock(&mut blocker).await.unwrap();
    for _ in 0..ATTEMPTS {
        let body = json!({
            "name": "blocked",
            "expires_at": in_days(&app, 30),
            "current_password": PASSWORD,
        });
        let refused = call(
            &router,
            "POST",
            "/v1/me/mcp-keys",
            &acme.session,
            Some(body),
        )
        .await;
        assert_eq!(refused.status, 503, "{}", refused.text);
    }
    blocker.commit().await.unwrap();
    assert_eq!(owner_sign_in(&app, "acme-lock-throttle").await, 200);
}

#[tokio::test]
async fn a_key_creation_that_ends_before_the_password_comparison_keeps_earlier_failures() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-early-throttle").await;
    let router = ats_api::app::router(
        common::state(app.pool.clone())
            .with_clock(app.clock.clone())
            .with_auth(ats_api::app::AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                ..ats_api::app::AuthConfig::default()
            })
            .with_passwords(app.passwords.clone())
            .with_lock_timeout(Duration::from_millis(200)),
        ats_api::app::LayerConfig::default(),
    );
    let create = async |password: &str| {
        let body = json!({
            "name": "early",
            "expires_at": in_days(&app, 30),
            "current_password": password,
        });
        call(
            &router,
            "POST",
            "/v1/me/mcp-keys",
            &acme.session,
            Some(body),
        )
        .await
    };
    for _ in 1..ATTEMPTS {
        let refused = create("not this one at all").await;
        assert_eq!(refused.status, 401, "{}", refused.text);
    }
    let counted = rows(&app, "login_throttle_windows").await;

    let mut blocker = testing::tenant_tx(&app.pool, acme.id).await;
    repo::organizations::lock(&mut blocker).await.unwrap();
    let refused = create(PASSWORD).await;
    assert_eq!(refused.status, 503, "{}", refused.text);
    blocker.commit().await.unwrap();

    assert_eq!(rows(&app, "login_throttle_windows").await, counted);
    let refused = create("not this one at all").await;
    assert_eq!(refused.status, 401, "{}", refused.text);
    assert_eq!(owner_sign_in(&app, "acme-early-throttle").await, 429);
}

/// Once the password matched, the account's earlier failures are forgotten, whether the key is
/// then created or refused.
#[tokio::test]
async fn a_correct_password_on_key_creation_clears_earlier_failures() {
    let app = AuthApp::new().await;
    for (slug, keys_before, status) in [("acme-cleared-refused", 5, 409), ("acme-cleared", 0, 201)]
    {
        let acme = org(&app, slug).await;
        for _ in 0..keys_before {
            new_key(&app, &acme.session).await;
        }
        let fail = async || {
            for _ in 1..ATTEMPTS {
                let body = json!({
                    "name": "guessed",
                    "expires_at": in_days(&app, 30),
                    "current_password": "not this one at all",
                });
                let refused = call(
                    &app.router,
                    "POST",
                    "/v1/me/mcp-keys",
                    &acme.session,
                    Some(body),
                )
                .await;
                assert_eq!(refused.status, 401, "{slug}: {}", refused.text);
            }
        };
        fail().await;
        let matched = create_key(&app, &acme.session, "matched").await;
        assert_eq!(matched.status, status, "{slug}: {}", matched.text);
        fail().await;
        assert_eq!(owner_sign_in(&app, slug).await, 200, "{slug}");
    }
}

#[tokio::test]
async fn a_wrong_password_on_key_creation_is_a_failed_sign_in() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-wrong-throttle").await;
    for _ in 0..ATTEMPTS {
        let body = json!({
            "name": "guessed",
            "expires_at": in_days(&app, 30),
            "current_password": "not this one at all",
        });
        let refused = call(
            &app.router,
            "POST",
            "/v1/me/mcp-keys",
            &acme.session,
            Some(body),
        )
        .await;
        assert_eq!(refused.status, 401, "{}", refused.text);
    }
    assert_eq!(owner_sign_in(&app, "acme-wrong-throttle").await, 429);
}

/// The stored hash changes between verification and the write, so the verified password is no
/// longer proven to be the user's: the attempt stays counted.
#[tokio::test]
async fn a_password_changed_under_key_creation_stays_a_failed_sign_in() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-changed-throttle").await;
    for _ in 0..ATTEMPTS {
        let held = HeldCreation::start(&app, acme.session.clone()).await;
        // Only the hash changes: a password change route would also settle the account's count.
        let hash = app.passwords.hash(PASSWORD).unwrap();
        let mut tx = testing::tenant_tx(&app.pool, acme.id).await;
        repo::users::set_password_hash(&mut tx, acme.owner, &hash)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let refused = held.finish().await;
        assert_eq!(refused.status, 401, "{}", refused.text);
    }
    assert_eq!(owner_sign_in(&app, "acme-changed-throttle").await, 429);
}

#[tokio::test]
async fn a_key_is_shown_once_listed_by_prefix_and_told_by_email() {
    let email = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(email.clone()).await;
    let acme = org(&app, "acme-mcp").await;

    let response = create_key(&app, &acme.session, "  Desk agent ").await;
    assert_eq!(response.status, 201, "{}", response.text);
    assert_eq!(response.headers["cache-control"], "no-store");
    let created = response.json();
    let key = created["key"].as_str().unwrap().to_owned();
    assert_eq!(created["name"], "Desk agent");
    assert!(key.starts_with(created["display_prefix"].as_str().unwrap()));

    app.background.idle().await;
    let sent = email.sent();
    assert_eq!(sent.len(), 1);
    assert!(!format!("{sent:?}").contains(&key));

    let listed = call(&app.router, "GET", "/v1/me/mcp-keys", &acme.session, None).await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    assert_eq!(listed.json()["items"].as_array().unwrap().len(), 1);
    assert!(!listed.text.contains(&key));
    let all = call(&app.router, "GET", "/v1/mcp-keys", &acme.session, None).await;
    assert_eq!(
        all.json()["items"][0]["user"]["id"],
        json!(acme.owner.as_uuid())
    );
    assert_eq!(all.json()["next_cursor"], Value::Null);
    // The two kinds never list together, and neither route reaches the other's keys.
    let organization = call(&app.router, "GET", "/v1/api-keys", &acme.session, None).await;
    assert_eq!(organization.json()["api_keys"], json!([]));
    let id = created["id"].as_str().unwrap();
    let cross = call(
        &app.router,
        "DELETE",
        &format!("/v1/api-keys/{id}"),
        &acme.session,
        None,
    )
    .await;
    assert_eq!(cross.status, 404, "{}", cross.text);

    for row in rows(&app, "audit_logs")
        .await
        .iter()
        .chain(&rows(&app, "api_keys").await)
    {
        assert!(!row.contains(&key[21..]), "{row}");
    }
    assert!(
        rows(&app, "audit_logs")
            .await
            .iter()
            .any(|row| row.contains("mcp_key.created"))
    );
}

#[tokio::test]
async fn creating_a_key_needs_the_password_a_live_slot_and_a_near_expiry() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-limits").await;
    let create = |body: Value| {
        call(
            &app.router,
            "POST",
            "/v1/me/mcp-keys",
            &acme.session,
            Some(body),
        )
    };

    let wrong = create(json!({ "name": "a", "expires_at": in_days(&app, 1), "current_password": "not this one at all" })).await;
    assert_eq!(wrong.status, 401, "{}", wrong.text);
    assert_eq!(
        wrong.json()["type"],
        "urn:talvoro:problem:invalid-credentials"
    );
    assert_eq!(rows(&app, "api_keys").await.len(), 0);
    assert_eq!(
        rows(&app, "login_throttle_windows").await.len(),
        2,
        "the attempt is counted"
    );

    for (days, code) in [(91, "expires_at.too_far"), (-1, "expires_at.in_past")] {
        let refused = create(
            json!({ "name": "a", "expires_at": in_days(&app, days), "current_password": PASSWORD }),
        )
        .await;
        assert_eq!(refused.status, 422, "{}", refused.text);
        assert_eq!(refused.json()["errors"][0]["code"], code);
    }

    for _ in 0..5 {
        new_key(&app, &acme.session).await;
    }
    let sixth = create_key(&app, &acme.session, "sixth").await;
    assert_eq!(sixth.status, 409, "{}", sixth.text);
    assert_eq!(sixth.json()["code"], "mcp_keys.limit");

    // Expired keys do not count.
    app.clock.advance(Duration::from_secs(31 * 24 * 60 * 60));
    let session = session_after(&app, acme.id, acme.owner).await;
    new_key(&app, &session).await;
}

/// A session created at the clock's present time.
async fn session_after(app: &AuthApp, org: OrganizationId, user: UserId) -> String {
    let now = ats_core::ai::Clock::now(app.clock.as_ref());
    testing::insert_session(&app.pool, org, user, now)
        .await
        .cookie_value()
        .to_owned()
}

#[tokio::test]
async fn only_recruiters_hiring_managers_admins_and_owners_manage_keys() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-roles").await;
    let (_, interviewer) = member(&app, &acme, BusinessUnitRole::Interviewer).await;
    let (_, recruiter) = member(&app, &acme, BusinessUnitRole::Recruiter).await;
    // An interviewer without a password is refused for the permission, not for the password.
    let without_password = testing::insert_user(
        &app.pool,
        acme.id,
        "interviewer-sso@acme.example",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        acme.id,
        without_password,
        acme.unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    let without_password = session_for(&app.pool, acme.id, without_password).await;

    let refused = create_key(&app, &without_password, "no").await;
    assert_eq!(refused.status, 403, "{}", refused.text);
    assert_eq!(refused.json()["code"], Value::Null, "{}", refused.text);
    let refused = create_key(&app, &interviewer, "no").await;
    assert_eq!(refused.status, 403, "{}", refused.text);
    let listed = call(&app.router, "GET", "/v1/me/mcp-keys", &interviewer, None).await;
    assert_eq!(listed.status, 403);
    let (id, _) = new_key(&app, &recruiter).await;
    let all = call(&app.router, "GET", "/v1/mcp-keys", &recruiter, None).await;
    assert_eq!(all.status, 403);
    // Another user's key is not found on the own route; an administrator revokes it.
    let other = call(
        &app.router,
        "DELETE",
        &format!("/v1/me/mcp-keys/{id}"),
        &acme.session,
        None,
    )
    .await;
    assert_eq!(other.status, 404, "{}", other.text);
    let admin = call(
        &app.router,
        "DELETE",
        &format!("/v1/mcp-keys/{id}"),
        &acme.session,
        None,
    )
    .await;
    assert_eq!(admin.status, 204, "{}", admin.text);
    assert!(
        rows(&app, "audit_logs")
            .await
            .iter()
            .any(|row| row.contains("mcp_key.revoked") && row.contains("revoked_by"))
    );

    // A recruiter of an archived unit only no longer holds the permission.
    testing::set_business_unit_state(&app.pool, acme.unit, true, false).await;
    let archived = create_key(&app, &recruiter, "no").await;
    assert_eq!(archived.status, 403, "{}", archived.text);

    // A user who signs in without a password is told so, and nothing is counted.
    let sso =
        testing::insert_user(&app.pool, acme.id, "sso@acme.example", OrgRole::Admin, None).await;
    let sso = session_for(&app.pool, acme.id, sso).await;
    let response = create_key(&app, &sso, "no").await;
    assert_eq!(response.status, 403, "{}", response.text);
    assert_eq!(response.json()["code"], "password-required");
}

#[tokio::test]
async fn a_key_runs_as_its_user_with_the_permissions_of_the_request() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-runs").await;
    let (user_id, session) = member(&app, &acme, BusinessUnitRole::Recruiter).await;
    let (_, key) = new_key(&app, &session).await;
    let arguments = json!({ "business_unit_id": acme.unit.as_uuid(), "title": "Data engineer" });

    let draft = tool(&app, &key, "ats_create_job_draft", arguments.clone()).await;
    assert_eq!(draft["isError"], false, "{draft}");
    assert_eq!(draft["structuredContent"]["status"], "draft");
    assert_eq!(
        draft["structuredContent"]["created_by"],
        json!({ "kind": "user", "id": user_id.as_uuid() })
    );
    let audit = rows(&app, "audit_logs").await;
    let created = audit
        .iter()
        .find(|row| row.contains("job.created"))
        .unwrap();
    assert!(
        created.contains("\"via\": \"mcp\"") && created.contains("via_api_key_id"),
        "{created}"
    );

    // The membership is read at each request.
    let response = call(
        &app.router,
        "PUT",
        &format!("/v1/users/{}/memberships", user_id.as_uuid()),
        &acme.session,
        Some(json!([{ "business_unit_id": acme.unit.as_uuid(), "role": "interviewer" }])),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let refused = tool(&app, &key, "ats_create_job_draft", arguments).await;
    assert_eq!(refused["isError"], true, "{refused}");
    assert_eq!(
        refused["structuredContent"]["type"],
        "urn:talvoro:problem:forbidden"
    );
}

#[tokio::test]
async fn revoked_expired_deactivated_and_mixed_credentials_do_not_authenticate() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-auth").await;
    let (user_id, session) = member(&app, &acme, BusinessUnitRole::Recruiter).await;
    let (id, revoked) = new_key(&app, &session).await;
    let (_, live) = new_key(&app, &session).await;
    assert_eq!(ping(&app, &live).await, 200);

    let response = call(
        &app.router,
        "DELETE",
        &format!("/v1/me/mcp-keys/{id}"),
        &session,
        None,
    )
    .await;
    assert_eq!(response.status, 204, "{}", response.text);
    // An agent sends no `Origin`: a key that does not authenticate is refused by authentication,
    // with or without the public one.
    assert_eq!(ping(&app, &revoked).await, 401);
    let unknown = format!("tlv_{}_{}", "0".repeat(12), "0".repeat(43));
    assert_eq!(ping(&app, &unknown).await, 401);
    let bearer = format!("Bearer {revoked}");
    let headers = [
        ("authorization", bearer.as_str()),
        ("origin", ORIGIN),
        ("content-type", "application/json"),
    ];
    let response = send(
        &app.router,
        request(&headers, message("ping", json!({})).to_string()),
    )
    .await;
    assert_eq!(response.status, 401, "{}", response.text);

    let bearer = format!("Bearer {live}");
    let cookie = format!("__Host-talvoro_session={session}");
    let status = async |extra: (&str, &str)| {
        let headers = [
            ("authorization", bearer.as_str()),
            ("content-type", "application/json"),
            extra,
        ];
        let ping = message("ping", json!({})).to_string();
        send(&app.router, request(&headers, ping))
            .await
            .status
            .as_u16()
    };
    let with_cookie = [
        ("authorization", bearer.as_str()),
        ("cookie", cookie.as_str()),
        ("origin", ORIGIN),
        ("content-type", "application/json"),
    ];
    let response = send(
        &app.router,
        request(&with_cookie, message("ping", json!({})).to_string()),
    )
    .await;
    assert_eq!(response.status, 401, "{}", response.text);
    // A key beside a cookie never falls back to the session.
    assert_eq!(status(("cookie", &cookie)).await, 401);
    assert_eq!(status(("origin", "https://rebound.example")).await, 403);
    assert_eq!(status(("origin", ORIGIN)).await, 200);

    // A session call needs the `Origin`.
    let headers = [
        ("cookie", cookie.as_str()),
        ("content-type", "application/json"),
    ];
    let response = send(
        &app.router,
        request(&headers, message("ping", json!({})).to_string()),
    )
    .await;
    assert_eq!(response.status, 403, "{}", response.text);
    assert_eq!(
        with_session(&app, &session, &message("ping", json!({})))
            .await
            .status,
        200
    );

    // An organization key has no `mcp:invoke`.
    let organization = call(
        &app.router,
        "POST",
        "/v1/api-keys",
        &acme.session,
        Some(json!({ "name": "ci", "grant": { "role": "admin" } })),
    )
    .await;
    let response = with_key(
        &app,
        organization.json()["key"].as_str().unwrap(),
        &message("ping", json!({})),
    )
    .await;
    assert_eq!(response.status, 403, "{}", response.text);
    assert_eq!(
        response.json()["type"],
        "urn:talvoro:problem:scope-required"
    );

    // An MCP key on a REST route is no key.
    for (method, uri) in [
        ("GET", "/v1/api-keys"),
        ("GET", "/v1/me/mcp-keys"),
        ("GET", "/v1/me"),
    ] {
        let response = send(
            &app.router,
            axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .header("authorization", &bearer)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status, 401, "{uri} {}", response.text);
    }
    let response = send(
        &app.router,
        axum::http::Request::builder()
            .method("POST")
            .uri(format!("/v1/business-units/{}/jobs", acme.unit.as_uuid()))
            .header("authorization", &bearer)
            .header("content-type", "application/json")
            .body(axum::body::Body::from(json!({ "title": "x" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(response.status, 403, "{}", response.text);
    assert_eq!(response.json()["type"], "urn:talvoro:problem:csrf-rejected");

    // Deactivation revokes the key, and reactivation restores none.
    for action in ["deactivate", "reactivate"] {
        let uri = format!("/v1/users/{}/{action}", user_id.as_uuid());
        let response = call(&app.router, "POST", &uri, &acme.session, None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        assert_eq!(ping(&app, &live).await, 401);
    }

    // Expiry is exact.
    let (_, key) = new_key(&app, &acme.session).await;
    app.clock.advance(Duration::from_secs(30 * 24 * 60 * 60));
    assert_eq!(ping(&app, &key).await, 401);
}

#[tokio::test]
async fn last_use_is_recorded_at_most_once_a_minute() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-use").await;
    let (_, key) = new_key(&app, &acme.session).await;
    let used = async || {
        let listed = call(&app.router, "GET", "/v1/me/mcp-keys", &acme.session, None).await;
        listed.json()["items"][0]["last_used_at"].clone()
    };
    assert_eq!(used().await, Value::Null);
    assert_eq!(ping(&app, &key).await, 200);
    let first = used().await;
    assert!(first.is_string());
    app.clock.advance(Duration::from_secs(30));
    assert_eq!(ping(&app, &key).await, 200);
    assert_eq!(used().await, first);
    app.clock.advance(Duration::from_secs(31));
    assert_eq!(ping(&app, &key).await, 200);
    assert_ne!(used().await, first);
}

#[tokio::test]
async fn a_password_change_and_a_reset_revoke_every_key_even_one_about_to_expire() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-recovery").await;
    let (_, key) = new_key(&app, &acme.session).await;
    // Another server's clock may already take this one as expired on the changing server.
    let short = call(
        &app.router,
        "POST",
        "/v1/me/mcp-keys",
        &acme.session,
        Some(json!({
            "name": "short",
            "expires_at": (ats_core::ai::Clock::now(app.clock.as_ref())
                + jiff::SignedDuration::from_secs(60))
            .to_string(),
            "current_password": PASSWORD,
        })),
    )
    .await;
    assert_eq!(short.status, 201, "{}", short.text);
    app.clock.advance(Duration::from_secs(61));
    let changed = call(
        &app.router,
        "POST",
        "/v1/me/password",
        &acme.session,
        Some(json!({ "current_password": PASSWORD, "new_password": "another long password 42" })),
    )
    .await;
    assert_eq!(changed.status, 204, "{}", changed.text);
    assert_eq!(unrevoked_keys(&app).await, 0);
    assert_eq!(ping(&app, &key).await, 401);

    let back = call(
        &app.router,
        "POST",
        "/v1/me/password",
        &acme.session,
        Some(json!({ "current_password": "another long password 42", "new_password": PASSWORD })),
    )
    .await;
    assert_eq!(back.status, 204, "{}", back.text);
    let (_, key) = new_key(&app, &acme.session).await;
    // Another server's clock may already take the key as expired: it is revoked all the same.
    app.clock.advance(Duration::from_secs(31 * 24 * 60 * 60));
    let now = ats_core::ai::Clock::now(app.clock.as_ref());
    let token = testing::insert_password_reset(&app.pool, acme.id, acme.owner, now).await;
    let confirmed = send(
        &app.router,
        common::session_request(
            "POST",
            "/v1/auth/password-reset/confirm",
            None,
            Some(&json!({ "token": token.expose(), "new_password": "a third long password 7" })),
        ),
    )
    .await;
    assert_eq!(confirmed.status, 204, "{}", confirmed.text);
    assert_eq!(unrevoked_keys(&app).await, 0);
    assert_eq!(ping(&app, &key).await, 401);
}

#[tokio::test]
async fn the_transport_answers_its_own_errors() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-transport").await;
    let (_, key) = new_key(&app, &acme.session).await;
    let bearer = format!("Bearer {key}");
    let ping_body = message("ping", json!({})).to_string();

    for method in ["GET", "DELETE"] {
        let response = send(
            &app.router,
            axum::http::Request::builder()
                .method(method)
                .uri("/mcp")
                .header("origin", ORIGIN)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(response.status, 405, "{}", response.text);
        assert_eq!(response.headers["allow"], "POST");
    }

    let send_with = async |extra: &[(&str, &str)], body: String| {
        let mut headers = vec![("authorization", bearer.as_str())];
        headers.extend_from_slice(extra);
        send(&app.router, request(&headers, body)).await
    };
    let json_type = ("content-type", "application/json");
    for (extra, status) in [
        (vec![], 415),
        (vec![("content-type", "text/plain")], 415),
        (vec![json_type, ("accept", "text/event-stream")], 406),
        (vec![json_type, ("accept", "application/json;q=0")], 406),
        (
            vec![json_type, ("accept", "application/json, text/event-stream")],
            200,
        ),
        (vec![json_type, ("mcp-protocol-version", "2025-03-26")], 400),
        (vec![json_type, ("mcp-protocol-version", "2025-11-25")], 200),
        (vec![json_type, ("mcp-session-id", "ignored")], 200),
    ] {
        let response = send_with(&extra, ping_body.clone()).await;
        assert_eq!(response.status, status, "{extra:?} {}", response.text);
        assert!(!response.headers.contains_key("mcp-session-id"));
    }
    let large = format!("{ping_body}{}", " ".repeat(1024 * 1024));
    assert_eq!(send_with(&[json_type], large).await.status, 413);

    for body in [
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 7, "result": {} }),
    ] {
        let response = with_key(&app, &key, &body).await;
        assert_eq!(response.status, 202, "{}", response.text);
        assert!(response.text.is_empty());
    }

    for (requested, answered) in [
        ("2025-06-18", "2025-06-18"),
        ("2025-11-25", "2025-11-25"),
        ("2024-11-05", "2025-11-25"),
    ] {
        let response = with_key(
            &app,
            &key,
            &message("initialize", json!({ "protocolVersion": requested })),
        )
        .await;
        let result = &response.json()["result"];
        assert_eq!(result["protocolVersion"], answered);
        assert_eq!(result["serverInfo"]["name"], "veytor");
        assert_eq!(
            result["capabilities"],
            json!({ "tools": { "listChanged": false } })
        );
    }

    let listed = with_key(&app, &key, &message("tools/list", json!({}))).await;
    let names: Vec<_> = listed.json()["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].clone())
        .collect();
    assert_eq!(
        names,
        [
            json!("ats_list_open_jobs"),
            json!("ats_create_job_draft"),
            json!("ats_search_talent_pool"),
            json!("ats_submit_human_gate_decision"),
            json!("ats_get_candidate_dossier"),
            json!("ats_move_application_stage"),
        ]
    );

    for (method, params, code, pointer) in [
        ("resources/list", json!({}), -32601, Value::Null),
        (
            "initialize",
            json!({}),
            -32602,
            json!("/params/protocolVersion"),
        ),
        ("tools/call", json!({}), -32602, json!("/params/name")),
        (
            "tools/call",
            json!({ "name": "ats_drop_database" }),
            -32602,
            json!("/params/name"),
        ),
        (
            "tools/call",
            json!({ "name": "ats_list_open_jobs", "arguments": [] }),
            -32602,
            json!("/params/arguments"),
        ),
    ] {
        let response = with_key(&app, &key, &message(method, params)).await;
        assert_eq!(response.status, 200, "{}", response.text);
        let error = &response.json()["error"];
        assert_eq!(error["code"], code, "{method}");
        assert_eq!(error["data"]["pointer"], pointer, "{method}");
    }
}

#[tokio::test]
async fn tool_errors_are_the_problem_details_of_the_rest_operation() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-errors").await;
    let other = org(&app, "other-errors").await;
    let (_, key) = new_key(&app, &acme.session).await;

    for (name, arguments, status, pointer) in [
        (
            "ats_create_job_draft",
            json!({ "title": "x" }),
            422,
            Some("/business_unit_id"),
        ),
        (
            "ats_create_job_draft",
            json!({ "business_unit_id": acme.unit.as_uuid() }),
            422,
            None,
        ),
        (
            "ats_create_job_draft",
            json!({ "business_unit_id": acme.unit.as_uuid(), "title": "" }),
            422,
            Some("/title"),
        ),
        (
            "ats_create_job_draft",
            json!({ "business_unit_id": acme.unit.as_uuid(), "title": "x", "status": "open" }),
            422,
            None,
        ),
        (
            "ats_create_job_draft",
            json!({ "business_unit_id": other.unit.as_uuid(), "title": "x" }),
            404,
            None,
        ),
        (
            "ats_list_open_jobs",
            json!({ "business_unit_id": other.unit.as_uuid() }),
            404,
            None,
        ),
        (
            "ats_list_open_jobs",
            json!({ "limit": 51 }),
            422,
            Some("/limit"),
        ),
        (
            "ats_list_open_jobs",
            json!({ "cursor": "bm90IG91cnM" }),
            400,
            None,
        ),
    ] {
        let result = tool(&app, &key, name, arguments.clone()).await;
        assert_eq!(result["isError"], true, "{arguments} {result}");
        let problem = &result["structuredContent"];
        assert_eq!(problem["status"], status, "{arguments} {result}");
        assert_eq!(result["content"][0]["text"], problem.to_string());
        if let Some(pointer) = pointer {
            assert_eq!(problem["errors"][0]["pointer"], pointer, "{result}");
        }
    }
}

/// An open job of `unit` whose latest approval was at `opened_at`.
async fn open_job(app: &AuthApp, org: &Org, unit: BusinessUnitId, opened_at: &str) -> String {
    let id = testing::pipeline::insert_job(&app.pool, org.id, unit).await;
    testing::system_execute(
        &app.pool,
        &format!(
            "UPDATE jobs SET status = 'open', opened_at = '{opened_at}'::timestamptz
             WHERE id = '{id}'"
        ),
    )
    .await;
    id.to_string()
}

#[tokio::test]
async fn open_jobs_of_the_readable_units_are_paged_latest_opened_first() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-open").await;
    let oldest = open_job(&app, &acme, acme.unit, "2026-01-01T00:00:00Z").await;
    let middle = open_job(&app, &acme, acme.other_unit, "2026-01-02T00:00:00Z").await;
    let newest = open_job(&app, &acme, acme.unit, "2026-01-03T00:00:00Z").await;
    testing::pipeline::insert_job(&app.pool, acme.id, acme.unit).await;
    let (_, owner) = new_key(&app, &acme.session).await;
    let (_, session) = member(&app, &acme, BusinessUnitRole::Recruiter).await;
    let (_, recruiter) = new_key(&app, &session).await;

    let ids = |result: &Value| -> Vec<String> {
        result["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|job| job["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let first = tool(&app, &owner, "ats_list_open_jobs", json!({ "limit": 2 })).await;
    assert_eq!(ids(&first), [newest.clone(), middle.clone()]);
    let cursor = first["structuredContent"]["next_cursor"].clone();
    let second = tool(
        &app,
        &owner,
        "ats_list_open_jobs",
        json!({ "limit": 2, "cursor": cursor }),
    )
    .await;
    assert_eq!(ids(&second), std::slice::from_ref(&oldest));
    assert_eq!(second["structuredContent"]["next_cursor"], Value::Null);
    // A unit without `jobs.read` is skipped, and asked for by name is refused.
    let own = tool(&app, &recruiter, "ats_list_open_jobs", json!({})).await;
    assert_eq!(ids(&own), [newest, oldest]);
    let other = tool(
        &app,
        &recruiter,
        "ats_list_open_jobs",
        json!({ "business_unit_id": acme.other_unit.as_uuid() }),
    )
    .await;
    assert_eq!(other["structuredContent"]["status"], 403, "{other}");
}

#[tokio::test]
async fn tool_calls_are_limited_to_120_a_minute_per_key() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-rate").await;
    let (_, key) = new_key(&app, &acme.session).await;
    let (_, second) = new_key(&app, &acme.session).await;
    let call = message("tools/call", json!({ "name": "ats_list_open_jobs" }));
    for _ in 0..120 {
        assert_eq!(with_key(&app, &key, &call).await.status, 200);
    }
    let limited = with_key(&app, &key, &call).await;
    assert_eq!(limited.status, 429, "{}", limited.text);
    assert!(limited.headers.contains_key("retry-after"));
    assert_eq!(with_key(&app, &second, &call).await.status, 200);
    app.clock.advance(Duration::from_secs(60));
    assert_eq!(with_key(&app, &key, &call).await.status, 200);
}

#[tokio::test]
async fn logs_name_only_known_methods_and_tools_and_never_a_secret() {
    let logs = common::CapturedLogs::default();
    let _guard = logs.install();
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-logs").await;
    let (_, key) = new_key(&app, &acme.session).await;
    with_key(&app, &key, &message("secret/method-zzz", json!({}))).await;
    with_key(
        &app,
        &key,
        &message("tools/call", json!({ "name": "tool-zzz" })),
    )
    .await;
    tool(
        &app,
        &key,
        "ats_create_job_draft",
        json!({ "business_unit_id": acme.unit.as_uuid(), "title": "Title-zzz" }),
    )
    .await;
    let text = logs.contents();
    assert!(text.contains("unknown"));
    assert!(text.contains(&key[..20]));
    for absent in ["method-zzz", "tool-zzz", "Title-zzz", &key[21..], PASSWORD] {
        assert!(!text.contains(absent), "{absent}");
    }
}

/// Any JSON value, a few levels deep.
fn any_json() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<f64>().prop_map(Value::from),
        ".{0,140}".prop_map(Value::from),
        prop_oneof![
            "2.0",
            "ping",
            "tools/call",
            "initialize",
            "ats_list_open_jobs"
        ]
        .prop_map(Value::from),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..4).prop_map(Value::from),
            proptest::collection::btree_map(
                prop_oneof![
                    "jsonrpc", "id", "method", "params", "result", "error", "name", "code",
                    "message", ".{0,6}"
                ],
                inner,
                0..5
            )
            .prop_map(|map| Value::Object(map.into_iter().collect())),
        ]
    })
}

/// Arbitrary bytes, arbitrary values, and valid requests with one member removed, retyped,
/// duplicated, or added, or wrapped in an array.
fn any_body() -> impl Strategy<Value = Vec<u8>> {
    let mutated = (0..6usize, 0..4usize, any_json()).prop_map(|(mutation, member, value)| {
        let mut request = message("ping", json!({}));
        let name = ["jsonrpc", "id", "method", "params"][member];
        match mutation {
            0 => {
                request.as_object_mut().unwrap().remove(name);
            }
            1 => request[name] = value,
            2 => request["extra"] = value,
            3 => return json!([request]).to_string(),
            4 => {
                let text = request.to_string();
                return format!("{},\"{name}\":{value}}}", &text[..text.len() - 1]);
            }
            _ => request["id"] = value,
        }
        request.to_string()
    });
    prop_oneof![
        proptest::collection::vec(any::<u8>(), 0..200),
        any_json().prop_map(|value| value.to_string().into_bytes()),
        mutated.prop_map(String::into_bytes),
    ]
}

/// The envelope through the route: never a `5xx`, and one well-formed response or `202`.
#[test]
fn every_body_gets_one_well_formed_answer() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (app, session) = runtime.block_on(async {
        let app = AuthApp::new().await;
        let acme = org(&app, "acme-envelope").await;
        (app, acme.session)
    });
    let cookie = format!("__Host-talvoro_session={session}");
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig::with_cases(400));
    runner
        .run(&any_body(), |body| {
            let headers = [
                ("cookie", cookie.as_str()),
                ("origin", ORIGIN),
                ("content-type", "application/json"),
            ];
            let response = runtime.block_on(send(&app.router, request(&headers, body.clone())));
            let status = response.status.as_u16();
            // The only HTTP error a body can cause is the limit on tool calls.
            prop_assert!(
                matches!(status, 200 | 202 | 429),
                "{status} {}",
                response.text
            );
            if status == 202 {
                prop_assert!(response.text.is_empty());
            }
            if status != 200 {
                return Ok(());
            }
            let answer = response.json();
            let answer = answer.as_object().unwrap();
            prop_assert_eq!(&answer["jsonrpc"], "2.0");
            prop_assert_ne!(answer.contains_key("result"), answer.contains_key("error"));
            let sent: Option<Value> = serde_json::from_slice(&body).ok();
            let id = &answer["id"];
            prop_assert!(
                id.is_null() || sent.is_some_and(|sent| &sent["id"] == id),
                "{id}"
            );
            if let Some(error) = answer.get("error") {
                let code = error["code"].as_i64().unwrap();
                prop_assert!([-32700, -32600, -32601, -32602, -32603].contains(&code));
                prop_assert_ne!(code, -32603);
            }
            Ok(())
        })
        .unwrap();
}

/// A key creation that verified the password before a password change committed issues nothing:
/// the write reads the session and the hash again, under the user's authorization lock.
#[tokio::test]
async fn a_password_change_between_verification_and_issue_refuses_the_key() {
    // The session that changes the password stays; every other one is revoked.
    for (same_session, problem) in [
        (true, "urn:talvoro:problem:invalid-credentials"),
        (false, "urn:talvoro:problem:unauthenticated"),
    ] {
        let app = AuthApp::new().await;
        let acme = org(&app, "acme-race").await;
        let creating = if same_session {
            acme.session.clone()
        } else {
            session_for(&app.pool, acme.id, acme.owner).await
        };
        let held = HeldCreation::start(&app, creating).await;

        let changed = call(
            &app.router,
            "POST",
            "/v1/me/password",
            &acme.session,
            Some(
                json!({ "current_password": PASSWORD, "new_password": "another long password 42" }),
            ),
        )
        .await;
        assert_eq!(changed.status, 204, "{}", changed.text);
        let response = held.finish().await;
        assert_eq!(response.status, 401, "{}", response.text);
        assert_eq!(response.json()["type"], problem);
        assert!(rows(&app, "api_keys").await.is_empty());
    }
}

/// A key creation that verified the password before a password reset committed issues nothing.
#[tokio::test]
async fn a_password_reset_between_verification_and_issue_refuses_the_key() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-reset-race").await;
    let held = HeldCreation::start(&app, acme.session.clone()).await;
    let now = ats_core::ai::Clock::now(app.clock.as_ref());
    let token = testing::insert_password_reset(&app.pool, acme.id, acme.owner, now).await;
    let confirmed = send(
        &app.router,
        common::session_request(
            "POST",
            "/v1/auth/password-reset/confirm",
            None,
            Some(&json!({ "token": token.expose(), "new_password": "a third long password 7" })),
        ),
    )
    .await;
    assert_eq!(confirmed.status, 204, "{}", confirmed.text);
    let response = held.finish().await;
    assert_eq!(response.status, 401, "{}", response.text);
    assert!(rows(&app, "api_keys").await.is_empty());
}

/// `GET /v1/me` answers `mcp_keys.manage_own` as the key routes do: an archived unit gives
/// nothing.
#[tokio::test]
async fn me_lists_manage_own_only_for_a_role_in_a_unit_that_is_not_archived() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-me").await;
    let (id, session) = member(&app, &acme, BusinessUnitRole::Recruiter).await;
    let lists_it = async || {
        let me = call(&app.router, "GET", "/v1/me", &session, None).await;
        assert_eq!(me.status, 200, "{}", me.text);
        let held = me.json()["permissions"]["organization"].clone();
        let held = held.as_array().unwrap();
        assert!(held.contains(&json!("organization.read")), "{held:?}");
        held.contains(&json!("mcp_keys.manage_own"))
    };
    assert!(lists_it().await);
    testing::set_business_unit_state(&app.pool, acme.unit, true, false).await;
    assert!(!lists_it().await);

    // Beside the archived unit, a role in an active one.
    testing::insert_membership(
        &app.pool,
        acme.id,
        id,
        acme.other_unit,
        BusinessUnitRole::HiringManager,
    )
    .await;
    assert!(lists_it().await);
}

/// The archive of the caller's last qualifying unit and an issuance, in both orders (ADR 0020
/// B1): an archive that commits first refuses the key; one that follows it succeeds as well.
#[tokio::test]
async fn an_archive_of_the_last_qualifying_unit_is_ordered_with_issuance() {
    let app = AuthApp::new().await;
    for (slug, archive_first) in [("acme-archive-first", true), ("acme-issue-first", false)] {
        let acme = org(&app, slug).await;
        let (_, session) = member(&app, &acme, BusinessUnitRole::Recruiter).await;
        let uri = format!("/v1/business-units/{}/archive", acme.unit.as_uuid());
        let archive = async || {
            let response = call(&app.router, "POST", &uri, &acme.session, None).await;
            assert_eq!(response.status, 200, "{}", response.text);
        };
        let held = HeldCreation::start(&app, session).await;
        let response = if archive_first {
            archive().await;
            held.finish().await
        } else {
            let response = held.finish().await;
            archive().await;
            response
        };
        let keys = rows(&app, "api_keys").await.len();
        if archive_first {
            assert_eq!(response.status, 403, "{}", response.text);
            assert_eq!(response.json()["type"], "urn:talvoro:problem:forbidden");
            assert_eq!(keys, 0);
        } else {
            assert_eq!(response.status, 201, "{}", response.text);
            assert_eq!(keys, 1);
        }
    }
}

/// Whatever another organization's ID or cursor a key sends, the tool answers an error and no
/// row of either organization changes.
#[test]
fn no_mcp_key_reaches_another_organization() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (app, key, targets, cursor) = runtime.block_on(async {
        let app = AuthApp::new().await;
        let acme = org(&app, "acme-tenant").await;
        let other = org(&app, "other-tenant").await;
        open_job(&app, &other, other.unit, "2026-01-01T00:00:00Z").await;
        open_job(&app, &other, other.unit, "2026-01-02T00:00:00Z").await;
        let (_, key) = new_key(&app, &acme.session).await;
        let (other_key_id, other_key) = new_key(&app, &other.session).await;
        let page = tool(
            &app,
            &other_key,
            "ats_list_open_jobs",
            json!({ "limit": 1 }),
        )
        .await;
        let cursor = page["structuredContent"]["next_cursor"]
            .as_str()
            .expect("a second page")
            .to_owned();
        for method in ["/v1/me/mcp-keys", "/v1/mcp-keys"] {
            let uri = format!("{method}/{other_key_id}");
            let response = call(&app.router, "DELETE", &uri, &acme.session, None).await;
            assert_eq!(response.status, 404, "{uri} {}", response.text);
        }
        (app, key, [other.unit, other.other_unit], cursor)
    });
    // The first calls record the key's use and start the rate limit window.
    runtime.block_on(tool(&app, &key, "ats_list_open_jobs", json!({})));
    let tables = ["jobs", "job_openings", "audit_logs", "api_keys"];
    let snapshot = || {
        runtime.block_on(async {
            let mut all = Vec::new();
            for table in tables {
                all.extend(rows(&app, table).await);
            }
            all
        })
    };
    let before = snapshot();
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig::with_cases(64));
    runner
        .run(&(0..3usize, 0..2usize, ".{1,40}"), |(case, unit, title)| {
            let unit = targets[unit].as_uuid();
            let (name, arguments, status) = match case {
                0 => (
                    "ats_create_job_draft",
                    json!({ "business_unit_id": unit, "title": title }),
                    404,
                ),
                1 => (
                    "ats_list_open_jobs",
                    json!({ "business_unit_id": unit }),
                    404,
                ),
                _ => ("ats_list_open_jobs", json!({ "cursor": cursor }), 400),
            };
            let result = runtime.block_on(tool(&app, &key, name, arguments));
            prop_assert_eq!(&result["isError"], true, "{}", result);
            prop_assert_eq!(&result["structuredContent"]["status"], status, "{}", result);
            Ok(())
        })
        .unwrap();
    assert_eq!(snapshot(), before);
}
