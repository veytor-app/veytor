//! ATS-001 S6, passwords, on a real PostgreSQL 17 database as a role that cannot bypass
//! row-level security:
//!
//! - AC 4: password reset (spec §7.4) through Mailpit end to end; unknown and deactivated
//!   addresses get the same `202` and nothing is sent; the per-address and per-IP limits hold on
//!   the injectable clock; confirming ends every session;
//! - AC 5: `POST /v1/me/password` ends every other session of the user and keeps the current
//!   one;
//! - AC 8: the reset request and its confirmation with a missing or foreign `Origin` are
//!   `403 csrf-rejected` and change nothing.
//!
//! The reset email is sent by a background task; tests wait for the app's background tasks to
//! finish (`BackgroundTasks::idle`), never on a timer.

mod common;

use std::sync::{Arc, mpsc};
use std::time::Duration;

use ats_core::auth::password::{Argon2Passwords, PasswordHasher};
use ats_core::auth::{OrgRole, UserStatus};
use ats_core::email::RecordingEmailSender;
use ats_core::testing;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};

use common::held::HeldVerification;
use common::team::{
    MailpitSender, OWNER_EMAIL, OWNER_PASSWORD, assert_problem, error_codes, link_token, org,
    public_post, recorded_token,
};
use common::{AuthApp, ORIGIN};

const RESET_PATH: &str = "/auth/reset-password";
const NEW_PASSWORD: &str = "a brand new password";

fn reset_body(slug: &str, email: &str) -> Value {
    json!({ "organization_slug": slug, "email": email })
}

/// `POST /v1/auth/password-reset` from `peer`, then waits for the background send.
async fn request_reset(app: &AuthApp, peer: &str, slug: &str, email: &str) -> common::TestResponse {
    let request = common::from_peer(
        common::session_request(
            "POST",
            "/v1/auth/password-reset",
            None,
            Some(&reset_body(slug, email)),
        ),
        peer,
    );
    let response = common::send(&app.router, request).await;
    app.background.idle().await;
    response
}

async fn confirm(app: &AuthApp, token: &str, password: &str) -> common::TestResponse {
    public_post(
        app,
        "/v1/auth/password-reset/confirm",
        json!({ "token": token, "new_password": password }),
    )
    .await
}

async fn recording_app() -> (AuthApp, Arc<RecordingEmailSender>) {
    let sender = Arc::new(RecordingEmailSender::new());
    (AuthApp::with_email(sender.clone()).await, sender)
}

/// AC 4 end to end through Mailpit: the link arrives, sets the password once, and ends every
/// session; the user is not signed in by it.
#[tokio::test]
async fn a_reset_link_arrives_and_sets_the_password_once() {
    let sender = MailpitSender::new();
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let second = common::session_for(&app.pool, acme.id, acme.owner).await;

    let response = request_reset(&app, common::PEER, " ACME ", " Owner@Example.com").await;
    assert_eq!(response.status, 202, "{}", response.text);
    assert_eq!(response.text, "");
    let (message_id, to) = sender.sent().pop().expect("one message");
    assert_eq!(to, OWNER_EMAIL);
    let message = sender
        .mailpit
        .find_by_message_id(&message_id, common::team::MAIL_WAIT)
        .await;
    assert_eq!(message.subject, "Reset your Veytor password");
    let token = link_token(&message.text, RESET_PATH);
    let rows = testing::snapshot(&app.pool, "password_reset_tokens").await;
    assert_eq!(rows.len(), 1);
    assert!(
        !rows[0].contains(&token),
        "only the hash is stored: {}",
        rows[0]
    );

    let confirmed = confirm(&app, &token, NEW_PASSWORD).await;
    assert_eq!(confirmed.status, 204, "{}", confirmed.text);
    assert!(
        confirmed.headers.get("set-cookie").is_none(),
        "not signed in"
    );
    for session in [&acme.owner_token, &second] {
        assert_problem(
            &common::me(&app.router, session).await,
            401,
            "unauthenticated",
        );
    }
    assert_problem(
        &common::sign_in(&app.router, "acme", OWNER_EMAIL, OWNER_PASSWORD).await,
        401,
        "invalid-credentials",
    );
    assert_eq!(
        common::sign_in(&app.router, "acme", OWNER_EMAIL, NEW_PASSWORD)
            .await
            .status,
        200
    );
    assert_problem(
        &confirm(&app, &token, "another new password").await,
        400,
        "invalid-token",
    );
}

/// AC 4: unknown organizations, unknown addresses, and deactivated users get the very same
/// `202`, and nothing is stored or sent.
#[tokio::test]
async fn unknown_and_deactivated_accounts_get_the_same_answer_and_nothing_is_sent() {
    let (app, sender) = recording_app().await;
    let acme = org(&app, "acme").await;
    let hash = Argon2Passwords::new().hash("their password long").unwrap();
    let gone = testing::insert_user(
        &app.pool,
        acme.id,
        "gone@example.com",
        OrgRole::Member,
        Some(&hash),
    )
    .await;
    testing::set_user_status(&app.pool, gone, UserStatus::Deactivated).await;

    let known = request_reset(&app, "192.0.2.1", "acme", OWNER_EMAIL).await;
    assert_eq!(sender.sent().len(), 1);
    for (slug, email) in [
        ("nowhere", OWNER_EMAIL),
        ("acme", "nobody@example.com"),
        ("acme", "gone@example.com"),
    ] {
        let response = request_reset(&app, "192.0.2.1", slug, email).await;
        assert_eq!(response.status, known.status);
        assert_eq!(response.text, known.text);
        let headers = |r: &common::TestResponse| {
            let mut names: Vec<_> = r
                .headers
                .keys()
                .map(|k| k.as_str().to_owned())
                .filter(|k| k != "x-request-id")
                .collect();
            names.sort();
            names
        };
        assert_eq!(headers(&response), headers(&known));
    }
    assert_eq!(sender.sent().len(), 1, "nothing more was sent");
    assert_eq!(
        testing::snapshot(&app.pool, "password_reset_tokens")
            .await
            .len(),
        1
    );

    assert_eq!(
        error_codes(&request_reset(&app, "192.0.2.1", "acme", "not an email").await),
        vec!["email.invalid"]
    );
}

/// AC 4: at most 3 links per (organization, address) per hour, still `202` beyond; at most 20
/// requests per client IP per hour, then `429` with `Retry-After`; the next hour opens both.
#[tokio::test]
async fn the_per_address_and_per_ip_limits_hold_and_reset_with_the_window() {
    let (app, sender) = recording_app().await;
    org(&app, "acme").await;
    for n in 0..4 {
        let response = request_reset(&app, &format!("198.51.100.{n}"), "acme", OWNER_EMAIL).await;
        assert_eq!(response.status, 202, "{}", response.text);
    }
    assert_eq!(sender.sent().len(), 3, "the fourth link is not sent");

    // 20 requests from one address, for any account, then `429`.
    for n in 0..20 {
        let response =
            request_reset(&app, "203.0.113.5", "acme", &format!("user{n}@example.com")).await;
        assert_eq!(response.status, 202, "request {n}: {}", response.text);
    }
    let limited = request_reset(&app, "203.0.113.5", "acme", "user@example.com").await;
    assert_problem(&limited, 429, "rate-limited");
    assert_eq!(limited.headers["retry-after"], "3600");
    assert_eq!(
        request_reset(&app, "203.0.113.6", "acme", "user@example.com")
            .await
            .status,
        202,
        "another address is not limited"
    );

    app.clock.advance(Duration::from_secs(3600));
    assert_eq!(
        request_reset(&app, "203.0.113.5", "acme", OWNER_EMAIL)
            .await
            .status,
        202
    );
    assert_eq!(sender.sent().len(), 4, "a new hour allows a new link");
}

/// §7.4: a new link revokes the previous one, and a link stops working after an hour on the
/// injectable clock.
#[tokio::test]
async fn a_newer_link_replaces_the_older_and_links_expire_after_an_hour() {
    let (app, sender) = recording_app().await;
    org(&app, "acme").await;
    request_reset(&app, common::PEER, "acme", OWNER_EMAIL).await;
    let first = recorded_token(&sender, RESET_PATH);
    request_reset(&app, common::PEER, "acme", OWNER_EMAIL).await;
    let second = recorded_token(&sender, RESET_PATH);
    assert_problem(
        &confirm(&app, &first, NEW_PASSWORD).await,
        400,
        "invalid-token",
    );

    assert_eq!(
        error_codes(&confirm(&app, &second, "short").await),
        vec!["new_password.too_short"]
    );
    assert_eq!(
        error_codes(&confirm(&app, &second, " OWNER@example.com ").await),
        vec!["new_password.equals_email"]
    );
    app.clock.advance(Duration::from_secs(3600));
    assert_problem(
        &confirm(&app, &second, NEW_PASSWORD).await,
        400,
        "invalid-token",
    );
    assert_problem(
        &confirm(&app, "garbage", NEW_PASSWORD).await,
        400,
        "invalid-token",
    );
}

/// A token whose user was deactivated after the request no longer works.
#[tokio::test]
async fn a_link_of_a_deactivated_user_is_invalid() {
    let (app, sender) = recording_app().await;
    let acme = org(&app, "acme").await;
    let hash = Argon2Passwords::new().hash("their password long").unwrap();
    let user = testing::insert_user(
        &app.pool,
        acme.id,
        "ana@example.com",
        OrgRole::Member,
        Some(&hash),
    )
    .await;
    request_reset(&app, common::PEER, "acme", "ana@example.com").await;
    let token = recorded_token(&sender, RESET_PATH);
    testing::set_user_status(&app.pool, user, UserStatus::Deactivated).await;
    assert_problem(
        &confirm(&app, &token, NEW_PASSWORD).await,
        400,
        "invalid-token",
    );
}

fn post(uri: &str, body: &Value, origin: Option<&str>) -> Request<Body> {
    let mut builder = Request::post(uri).header("content-type", "application/json");
    if let Some(origin) = origin {
        builder = builder.header("origin", origin);
    }
    common::from_peer(
        builder.body(Body::from(body.to_string())).unwrap(),
        common::PEER,
    )
}

/// AC 8: the reset request and its confirmation without the public `Origin` are rejected before
/// they run: nothing is stored or sent, and the link still works.
#[tokio::test]
async fn reset_routes_without_the_public_origin_are_csrf_rejected() {
    let (app, sender) = recording_app().await;
    org(&app, "acme").await;
    request_reset(&app, common::PEER, "acme", OWNER_EMAIL).await;
    let token = recorded_token(&sender, RESET_PATH);
    let before = testing::tenant_digest(&app.pool).await;
    let windows = testing::snapshot(&app.pool, "password_reset_windows").await;

    for origin in [None, Some("https://evil.example.com")] {
        for (uri, body) in [
            ("/v1/auth/password-reset", reset_body("acme", OWNER_EMAIL)),
            (
                "/v1/auth/password-reset/confirm",
                json!({ "token": token, "new_password": NEW_PASSWORD }),
            ),
        ] {
            let response = common::send(&app.router, post(uri, &body, origin)).await;
            app.background.idle().await;
            assert_problem(&response, 403, "csrf-rejected");
        }
    }
    assert_eq!(testing::tenant_digest(&app.pool).await, before);
    assert_eq!(
        testing::snapshot(&app.pool, "password_reset_windows").await,
        windows
    );
    assert_eq!(sender.sent().len(), 1, "nothing more was sent");
    let confirmed = common::send(
        &app.router,
        post(
            "/v1/auth/password-reset/confirm",
            &json!({ "token": token, "new_password": NEW_PASSWORD }),
            Some(ORIGIN),
        ),
    )
    .await;
    assert_eq!(
        confirmed.status, 204,
        "the link still works: {}",
        confirmed.text
    );
}

/// Without an email sender a reset request still answers `202` and stores nothing.
#[tokio::test]
async fn without_an_email_sender_a_reset_stores_nothing() {
    let app = AuthApp::new().await;
    org(&app, "acme").await;
    let response = request_reset(&app, common::PEER, "acme", OWNER_EMAIL).await;
    assert_eq!(response.status, 202);
    assert!(
        testing::snapshot(&app.pool, "password_reset_tokens")
            .await
            .is_empty()
    );
}

async fn change(app: &AuthApp, token: &str, current: &str, new: &str) -> common::TestResponse {
    common::call(
        &app.router,
        "POST",
        "/v1/me/password",
        token,
        Some(json!({ "current_password": current, "new_password": new })),
    )
    .await
}

/// AC 5: a password change ends every other session of the user and keeps the current one.
#[tokio::test]
async fn changing_the_password_keeps_this_session_and_ends_the_others() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let other = common::session_for(&app.pool, acme.id, acme.owner).await;
    let admin = testing::insert_user(
        &app.pool,
        acme.id,
        "admin@example.com",
        OrgRole::Admin,
        None,
    )
    .await;
    let admin_session = common::session_for(&app.pool, acme.id, admin).await;

    let changed = change(&app, &acme.owner_token, OWNER_PASSWORD, NEW_PASSWORD).await;
    assert_eq!(changed.status, 204, "{}", changed.text);
    assert_eq!(common::me(&app.router, &acme.owner_token).await.status, 200);
    assert_problem(
        &common::me(&app.router, &other).await,
        401,
        "unauthenticated",
    );
    assert_eq!(
        common::me(&app.router, &admin_session).await.status,
        200,
        "another user's session stays"
    );
    assert_eq!(
        common::sign_in(&app.router, "acme", OWNER_EMAIL, NEW_PASSWORD)
            .await
            .status,
        200
    );
    assert_problem(
        &common::sign_in(&app.router, "acme", OWNER_EMAIL, OWNER_PASSWORD).await,
        401,
        "invalid-credentials",
    );
    assert_eq!(
        error_codes(&change(&app, &acme.owner_token, NEW_PASSWORD, "short").await),
        vec!["new_password.too_short"]
    );
}

/// §7.3: a wrong current password is `401 invalid-credentials` and counts toward the sign-in
/// limit of the account: the sixth wrong attempt in a window is `429`, and so is sign-in.
#[tokio::test]
async fn a_wrong_current_password_counts_toward_the_sign_in_limit() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let other = common::session_for(&app.pool, acme.id, acme.owner).await;
    for _ in 0..5 {
        let response = change(&app, &acme.owner_token, "not my password", NEW_PASSWORD).await;
        assert_problem(&response, 401, "invalid-credentials");
    }
    let limited = change(&app, &acme.owner_token, OWNER_PASSWORD, NEW_PASSWORD).await;
    assert_problem(&limited, 429, "rate-limited");
    assert!(limited.headers.contains_key("retry-after"));
    assert_problem(
        &common::sign_in(&app.router, "acme", OWNER_EMAIL, OWNER_PASSWORD).await,
        429,
        "rate-limited",
    );
    assert_eq!(
        common::me(&app.router, &other).await.status,
        200,
        "nothing changed"
    );

    app.clock.advance(Duration::from_secs(15 * 60));
    assert_eq!(
        change(&app, &acme.owner_token, OWNER_PASSWORD, NEW_PASSWORD)
            .await
            .status,
        204
    );
}

// ---------------------------------------------------------------------------------------------
// The password change against writes that commit between its verification and its write.
//
// The change is held on a gated hasher after it verified the current password; the competing
// write commits (or, for the reset in flight, is observed waiting with `pg_blocking_pids` and
// then commits); the change must then refuse as a wrong current password, keep the competing
// write's hash, and not count as a throttle success. No test sleeps.

const RESET_PASSWORD: &str = "reset new password";

/// A password change stopped after it verified the current password.
struct HeldChange {
    task: tokio::task::JoinHandle<common::TestResponse>,
    release: mpsc::Sender<()>,
}

impl HeldChange {
    /// Starts a change on a router whose hasher gates the verification, and returns once the
    /// verification is done.
    async fn start(app: &AuthApp, token: &str, current: &str, new: &str) -> Self {
        Self::start_with(app, token, current, new, None).await
    }

    /// As [`HeldChange::start`], on a router whose `lock_timeout` is `lock_timeout` when given.
    async fn start_with(
        app: &AuthApp,
        token: &str,
        current: &str,
        new: &str,
        lock_timeout: Option<Duration>,
    ) -> Self {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let mut state = common::state(app.pool.clone());
        if let Some(lock_timeout) = lock_timeout {
            state = state.with_lock_timeout(lock_timeout);
        }
        let router = ats_api::app::router(
            state
                .with_clock(app.clock.clone())
                .with_auth(ats_api::app::AuthConfig {
                    public_origin: Some(ORIGIN.to_owned()),
                    ..ats_api::app::AuthConfig::default()
                })
                .with_passwords(Arc::new(HeldVerification::new(reached_tx, release_rx))),
            ats_api::app::LayerConfig::default(),
        );
        let token = token.to_owned();
        let body = json!({ "current_password": current, "new_password": new });
        let task = tokio::spawn(async move {
            common::call(&router, "POST", "/v1/me/password", &token, Some(body)).await
        });
        tokio::task::spawn_blocking(move || reached_rx.recv())
            .await
            .unwrap()
            .expect("the change verified the current password");
        Self {
            task,
            release: release_tx,
        }
    }

    /// Lets the change go on to its write, without waiting for it.
    fn release(&self) {
        self.release.send(()).unwrap();
    }

    async fn finish(self) -> common::TestResponse {
        self.release();
        self.task.await.unwrap()
    }
}

/// Whether `password` is the stored password of `user_id`.
async fn password_matches(app: &AuthApp, user_id: ats_core::ids::UserId, password: &str) -> bool {
    let stored = testing::password_hash(&app.pool, user_id).await;
    Argon2Passwords::new()
        .verify(password, stored.as_deref())
        .matched
}

/// The number of login throttle windows and their summed failures: a counted failure is
/// `(2, 2)` (account and client), a settled success is `(1, 0)` (the account rows cleared and
/// the client reservation given back).
async fn throttle_counts(app: &AuthApp) -> (i64, i64) {
    sqlx::query_as::<_, (i64, i64)>(
        "SELECT count(*), coalesce(sum(failures), 0)::bigint FROM login_throttle_windows",
    )
    .fetch_one(&app.pool)
    .await
    .expect("read the throttle windows")
}

/// A reset confirmation that commits while the change verifies refuses the change: the reset's
/// hash is kept, and the refused change is not a throttle success.
#[tokio::test]
async fn a_reset_committed_while_the_change_verifies_refuses_the_change() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let held = HeldChange::start(&app, &acme.owner_token, OWNER_PASSWORD, NEW_PASSWORD).await;

    let reset =
        testing::insert_password_reset(&app.pool, acme.id, acme.owner, common::start_time()).await;
    let confirmed = confirm(&app, reset.expose(), RESET_PASSWORD).await;
    assert_eq!(confirmed.status, 204, "{}", confirmed.text);

    let response = held.finish().await;
    assert_problem(&response, 401, "invalid-credentials");
    assert!(
        password_matches(&app, acme.owner, RESET_PASSWORD).await,
        "the reset's hash is kept"
    );
    assert!(!password_matches(&app, acme.owner, NEW_PASSWORD).await);
    assert!(!password_matches(&app, acme.owner, OWNER_PASSWORD).await);
    assert_problem(
        &common::me(&app.router, &acme.owner_token).await,
        401,
        "unauthenticated",
    );
    assert_eq!(
        throttle_counts(&app).await,
        (2, 2),
        "a refused change must not count as a success for the throttle reservation"
    );
}

/// A reset confirmation still in flight when the change reaches its write makes the change
/// wait for the user row, and then refuse it: no change outlives the reset it raced.
#[tokio::test]
async fn a_reset_in_flight_makes_the_change_wait_and_then_refuse_it() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let earlier =
        testing::insert_session(&app.pool, acme.id, acme.owner, common::start_time()).await;
    let reset =
        testing::insert_password_reset(&app.pool, acme.id, acme.owner, common::start_time()).await;

    // A transaction that holds the earlier session's row keeps the reset confirmation in
    // flight after it changed the user's hash: its delete of the user's sessions waits here.
    let mut blocker = app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *blocker)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM sessions WHERE token_hash = $1 FOR SHARE")
        .bind(&earlier.hash()[..])
        .fetch_one(&mut *blocker)
        .await
        .unwrap();
    let blocker_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *blocker)
        .await
        .unwrap();
    let confirming = {
        let router = app.router.clone();
        let body = json!({ "token": reset.expose(), "new_password": RESET_PASSWORD });
        tokio::spawn(async move {
            common::send(
                &router,
                common::session_request(
                    "POST",
                    "/v1/auth/password-reset/confirm",
                    None,
                    Some(&body),
                ),
            )
            .await
        })
    };
    tokio::time::timeout(
        Duration::from_secs(10),
        testing::until_someone_waits_on(&app.pool, blocker_pid),
    )
    .await
    .expect("the reset confirmation reaches the held session");

    // The initiating session starts after the reset's delete has begun, so the reset does not
    // end it; the change still races the reset's hash.
    let initiating =
        testing::insert_session(&app.pool, acme.id, acme.owner, common::start_time()).await;
    let changing = {
        let router = app.router.clone();
        let token = initiating.cookie_value().to_owned();
        let body = json!({ "current_password": OWNER_PASSWORD, "new_password": NEW_PASSWORD });
        tokio::spawn(async move {
            common::call(&router, "POST", "/v1/me/password", &token, Some(body)).await
        })
    };

    // The change now writes its hash: it waits for the reset, which holds the user row.
    tokio::time::timeout(
        Duration::from_secs(10),
        testing::until_waiters_on(&app.pool, blocker_pid, 2),
    )
    .await
    .expect("the change waits behind the reset confirmation");
    blocker.commit().await.unwrap();

    assert_eq!(confirming.await.unwrap().status, 204);
    let response = changing.await.unwrap();
    assert_problem(&response, 401, "invalid-credentials");
    assert!(
        password_matches(&app, acme.owner, RESET_PASSWORD).await,
        "the reset's hash is kept"
    );
    assert!(!password_matches(&app, acme.owner, NEW_PASSWORD).await);
    assert_eq!(
        common::me(&app.router, initiating.cookie_value())
            .await
            .status,
        200,
        "the refused change ends no session"
    );
    assert_eq!(
        throttle_counts(&app).await,
        (2, 2),
        "a refused change must not count as a success for the throttle reservation"
    );
}

/// A deactivation that commits while the change verifies refuses the change and keeps the
/// verified hash.
#[tokio::test]
async fn a_deactivation_committed_while_the_change_verifies_refuses_it() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let held = HeldChange::start(&app, &acme.owner_token, OWNER_PASSWORD, NEW_PASSWORD).await;

    testing::set_user_status(&app.pool, acme.owner, UserStatus::Deactivated).await;
    let response = held.finish().await;

    assert_problem(&response, 401, "invalid-credentials");
    assert!(
        password_matches(&app, acme.owner, OWNER_PASSWORD).await,
        "the hash is unchanged"
    );
    assert!(!password_matches(&app, acme.owner, NEW_PASSWORD).await);
    assert_eq!(throttle_counts(&app).await, (2, 2));
}

/// The initiating session ending while the change verifies refuses the change and keeps the
/// verified hash, even though the hash and the status still match.
#[tokio::test]
async fn the_initiating_session_ending_while_the_change_verifies_refuses_it() {
    use ats_core::auth::sessions;
    use ats_core::repo;

    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let held = HeldChange::start(&app, &acme.owner_token, OWNER_PASSWORD, NEW_PASSWORD).await;

    let token = ats_core::auth::sessions::SessionToken::from_cookie_value(&acme.owner_token)
        .expect("the owner's session token");
    let caller = sessions::resolve(&app.pool, &token, common::start_time())
        .await
        .unwrap()
        .expect("the owner's session")
        .0;
    let mut tx = testing::tenant_tx(&app.pool, acme.id).await;
    assert!(
        repo::sessions::revoke(&mut tx, caller.session_id(), common::start_time())
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    let response = held.finish().await;
    assert_problem(&response, 401, "invalid-credentials");
    assert!(
        password_matches(&app, acme.owner, OWNER_PASSWORD).await,
        "the hash is unchanged"
    );
    assert!(!password_matches(&app, acme.owner, NEW_PASSWORD).await);
    assert_eq!(throttle_counts(&app).await, (2, 2));
}

/// Two sessions of one user changing the password concurrently: the change
/// that takes the authorization lock second answers `401` and changes nothing,
/// and its session is one the first change revoked.
#[tokio::test]
async fn two_sessions_changing_the_password_concurrently_second_locker_gets_401() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let second = common::session_for(&app.pool, acme.id, acme.owner).await;
    let other_new = "another new password";

    let first = HeldChange::start(&app, &acme.owner_token, OWNER_PASSWORD, NEW_PASSWORD).await;
    let second_held = HeldChange::start(&app, &second, OWNER_PASSWORD, other_new).await;

    // A transaction holding the user row pauses the first change after it took
    // the authorization lock (its first lock) and before it can write. The
    // second change, released next, is observed waiting on that lock behind
    // the first (`pg_blocking_pids`) before either change finishes.
    let mut blocker = testing::tenant_tx(&app.pool, acme.id).await;
    ats_core::repo::users::lock_for_sign_in(&mut blocker, acme.owner)
        .await
        .unwrap()
        .expect("the owner");
    let blocker_pid = testing::backend_pid(&mut blocker).await;

    first.release();
    tokio::time::timeout(
        Duration::from_secs(10),
        testing::until_waiters_on(&app.pool, blocker_pid, 1),
    )
    .await
    .expect("the first change waits on the held user row, authorization lock taken");
    let first_pid: i32 = sqlx::query_scalar(
        "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))",
    )
    .bind(blocker_pid)
    .fetch_one(&app.pool)
    .await
    .unwrap();

    second_held.release();
    tokio::time::timeout(
        Duration::from_secs(10),
        testing::until_waiters_on(&app.pool, first_pid, 1),
    )
    .await
    .expect("the second change waits on the authorization lock behind the first");
    blocker.commit().await.unwrap();

    let response = first.task.await.unwrap();
    assert_eq!(response.status, 204, "{}", response.text);

    let response = second_held.task.await.unwrap();
    assert_problem(&response, 401, "invalid-credentials");
    assert!(
        password_matches(&app, acme.owner, NEW_PASSWORD).await,
        "the first change kept its hash"
    );
    assert!(!password_matches(&app, acme.owner, other_new).await);
    assert!(!password_matches(&app, acme.owner, OWNER_PASSWORD).await);
    assert_eq!(
        common::me(&app.router, &acme.owner_token).await.status,
        200,
        "the changing session stays"
    );
    assert_problem(
        &common::me(&app.router, &second).await,
        401,
        "unauthenticated",
    );
}

/// The session of the change expires while the change waits for the user row: the clock is read
/// after the lock is granted, so the change is refused, the hash is kept, and the throttle
/// reservation stays counted.
#[tokio::test]
async fn a_session_that_expires_while_the_change_waits_for_the_user_row_refuses_it() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let held = HeldChange::start(&app, &acme.owner_token, OWNER_PASSWORD, NEW_PASSWORD).await;

    let mut blocker = testing::tenant_tx(&app.pool, acme.id).await;
    ats_core::repo::users::lock_for_sign_in(&mut blocker, acme.owner)
        .await
        .unwrap()
        .expect("the owner");
    let blocker_pid = testing::backend_pid(&mut blocker).await;
    held.release();
    tokio::time::timeout(
        Duration::from_secs(10),
        testing::until_waiters_on(&app.pool, blocker_pid, 1),
    )
    .await
    .expect("the change waits on the held user row");

    // Past the idle and the absolute expiry of every session.
    app.clock.advance(Duration::from_secs(365 * 86_400));
    blocker.commit().await.unwrap();

    let response = held.task.await.unwrap();
    assert_problem(&response, 401, "invalid-credentials");
    assert!(
        password_matches(&app, acme.owner, OWNER_PASSWORD).await,
        "the hash is unchanged"
    );
    assert!(!password_matches(&app, acme.owner, NEW_PASSWORD).await);
    assert_eq!(throttle_counts(&app).await, (2, 2));
}

/// On a database whose default is repeatable read, a reset confirmation that commits after the
/// change verified still refuses the change as `401 invalid-credentials` (not a `500` from a
/// serialization failure), and nothing is written.
#[tokio::test]
async fn a_competing_commit_on_a_repeatable_read_database_refuses_the_change_with_401() {
    let app = AuthApp::with_repeatable_read(None).await;
    let acme = org(&app, "acme").await;
    let held = HeldChange::start(&app, &acme.owner_token, OWNER_PASSWORD, NEW_PASSWORD).await;

    let reset =
        testing::insert_password_reset(&app.pool, acme.id, acme.owner, common::start_time()).await;
    let confirmed = confirm(&app, reset.expose(), RESET_PASSWORD).await;
    assert_eq!(confirmed.status, 204, "{}", confirmed.text);

    let response = held.finish().await;
    assert_problem(&response, 401, "invalid-credentials");
    assert!(password_matches(&app, acme.owner, RESET_PASSWORD).await);
    assert!(!password_matches(&app, acme.owner, NEW_PASSWORD).await);
    assert_eq!(throttle_counts(&app).await, (2, 2));
}

/// A transaction that holds the initiating session's row longer than the `lock_timeout` makes
/// the change answer the retryable `503`: nothing is written and the reservation stays counted.
#[tokio::test]
async fn a_held_session_row_makes_the_change_answer_a_retryable_503() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let held = HeldChange::start_with(
        &app,
        &acme.owner_token,
        OWNER_PASSWORD,
        NEW_PASSWORD,
        Some(Duration::from_secs(1)),
    )
    .await;

    let token = ats_core::auth::sessions::SessionToken::from_cookie_value(&acme.owner_token)
        .expect("the owner's session token");
    let (caller, _) = ats_core::auth::sessions::resolve(&app.pool, &token, common::start_time())
        .await
        .unwrap()
        .expect("the owner's session");
    let mut blocker = testing::tenant_tx(&app.pool, acme.id).await;
    ats_core::repo::sessions::share_times(&mut blocker, caller.session_id())
        .await
        .unwrap()
        .expect("the session");
    let blocker_pid = testing::backend_pid(&mut blocker).await;
    held.release();
    tokio::time::timeout(
        Duration::from_secs(10),
        testing::until_waiters_on(&app.pool, blocker_pid, 1),
    )
    .await
    .expect("the change waits on the held session row");

    let response = held.task.await.unwrap();
    assert_eq!(response.status, 503, "{}", response.text);
    blocker.commit().await.unwrap();
    assert!(
        password_matches(&app, acme.owner, OWNER_PASSWORD).await,
        "the hash is unchanged"
    );
    assert!(!password_matches(&app, acme.owner, NEW_PASSWORD).await);
    assert_eq!(throttle_counts(&app).await, (2, 2));
}

/// On a database whose default is repeatable read, a reset confirmation that waits for the
/// authorization lock still ends what its holder committed during the wait: the reset reads
/// after the lock is granted, not from a snapshot taken before it.
#[tokio::test]
async fn a_reset_on_a_repeatable_read_database_ends_what_committed_while_it_waited() {
    let app = Arc::new(AuthApp::with_repeatable_read(None).await);
    let acme = org(&app, "acme").await;
    let reset =
        testing::insert_password_reset(&app.pool, acme.id, acme.owner, common::start_time()).await;

    let mut holder = testing::guarded_tenant_tx(&app.pool, acme.id, Duration::from_secs(10)).await;
    ats_core::repo::authorization::lock_user(&mut holder, acme.owner)
        .await
        .unwrap();
    let holder_pid = testing::backend_pid(&mut holder).await;

    let confirming = tokio::spawn({
        let app = app.clone();
        async move { confirm(&app, reset.expose(), RESET_PASSWORD).await }
    });
    testing::until_waiters_on(&app.pool, holder_pid, 1).await;

    let session = common::session_for(&app.pool, acme.id, acme.owner).await;
    ats_core::repo::mcp_keys::create(
        &mut holder,
        ats_core::ids::ApiKeyId::new(),
        &ats_core::auth::api_keys::ApiKeyToken::generate(),
        "Created during the wait",
        acme.owner,
        common::start_time(),
        common::start_time() + jiff::SignedDuration::from_hours(24),
    )
    .await
    .unwrap();
    holder.commit().await.unwrap();

    let confirmed = confirming.await.unwrap();
    assert_eq!(confirmed.status, 204, "{}", confirmed.text);
    assert_problem(
        &common::me(&app.router, &session).await,
        401,
        "unauthenticated",
    );
    let mut tx = testing::tenant_tx(&app.pool, acme.id).await;
    let keys = ats_core::repo::mcp_keys::list_for_user(&mut tx, acme.owner)
        .await
        .unwrap();
    assert_eq!(keys.len(), 1);
    assert!(keys[0].revoked_at.is_some(), "the MCP key is revoked");
}

async fn assert_link_is_invalid(app: &AuthApp, token: &str) {
    assert_problem(
        &confirm(app, token, NEW_PASSWORD).await,
        400,
        "invalid-token",
    );
}

async fn assert_link_works(app: &AuthApp, token: &str) {
    let confirmed = confirm(app, token, RESET_PASSWORD).await;
    assert_eq!(confirmed.status, 204, "{}", confirmed.text);
}

/// A confirmed reset ends every other unused link of that user, and of nobody else.
#[tokio::test]
async fn a_confirmed_reset_ends_the_users_other_links() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let globex = org(&app, "globex").await;
    let admin = testing::insert_user(
        &app.pool,
        acme.id,
        "admin@example.com",
        OrgRole::Admin,
        None,
    )
    .await;
    let now = common::start_time();
    let used = testing::insert_password_reset(&app.pool, acme.id, acme.owner, now).await;
    let other = testing::insert_password_reset(&app.pool, acme.id, acme.owner, now).await;
    let colleague = testing::insert_password_reset(&app.pool, acme.id, admin, now).await;
    let foreign = testing::insert_password_reset(&app.pool, globex.id, globex.owner, now).await;

    assert_link_works(&app, used.expose()).await;

    assert_link_is_invalid(&app, other.expose()).await;
    assert_link_works(&app, colleague.expose()).await;
    assert_link_works(&app, foreign.expose()).await;
}

/// A refused confirmation, for the password rules or for a used link, ends no link.
#[tokio::test]
async fn a_refused_confirmation_keeps_the_users_links() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let now = common::start_time();
    let used = testing::insert_password_reset(&app.pool, acme.id, acme.owner, now).await;
    assert_link_works(&app, used.expose()).await;
    let first = testing::insert_password_reset(&app.pool, acme.id, acme.owner, now).await;
    let second = testing::insert_password_reset(&app.pool, acme.id, acme.owner, now).await;

    assert_eq!(
        error_codes(&confirm(&app, first.expose(), "short").await),
        vec!["new_password.too_short"]
    );
    assert_link_is_invalid(&app, used.expose()).await;

    let rows = testing::snapshot(&app.pool, "password_reset_tokens").await;
    assert_eq!(rows.len(), 3, "the used token and both unused ones");
    assert_link_works(&app, second.expose()).await;
}

/// A link requested before a signed-in password change stops working with it.
#[tokio::test]
async fn a_password_change_ends_the_users_links() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let link =
        testing::insert_password_reset(&app.pool, acme.id, acme.owner, common::start_time()).await;

    let changed = change(&app, &acme.owner_token, OWNER_PASSWORD, NEW_PASSWORD).await;
    assert_eq!(changed.status, 204, "{}", changed.text);

    assert_link_is_invalid(&app, link.expose()).await;
    assert!(password_matches(&app, acme.owner, NEW_PASSWORD).await);
}

/// A refused password change leaves the link valid.
#[tokio::test]
async fn a_refused_password_change_keeps_the_users_links() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let link =
        testing::insert_password_reset(&app.pool, acme.id, acme.owner, common::start_time()).await;

    assert_problem(
        &change(&app, &acme.owner_token, "not the password", NEW_PASSWORD).await,
        401,
        "invalid-credentials",
    );

    assert_link_works(&app, link.expose()).await;
}
