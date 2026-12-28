//! The connect flow against the mock providers (interview scheduling spec §7.3).

mod common;

use std::sync::Arc;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_api::auth::SESSION_COOKIE;
use ats_calendar_mock::{Account, CalendarMock, Fault};
use ats_core::auth::api_keys::Guard;
use ats_core::auth::sessions::{self, SessionToken};
use ats_core::auth::{OrgRole, SessionSettings};
use ats_core::db::DbError;
use ats_core::ids::BusinessUnitId;
use ats_core::ids::{OrganizationId, UserId};
use ats_core::privacy::audit::{Actor, CalendarDisconnectedBy};
use ats_core::repo;
use ats_core::scheduling::calendar::OAuthClient;
use ats_core::scheduling::calendar::adapters::{google, microsoft};
use ats_core::scheduling::calendar::{CalendarError, Interval, ReconnectReason};
use ats_core::scheduling::connections::{self, CalendarProviders, ConnectError, Context, Usable};
use ats_core::scheduling::lock::lock_interviewers;
use ats_core::secrets::{SecretContext, SecretKeys};
use ats_core::tenancy::{TenantScope, TenantTx};
use ats_core::testing::insert_candidate;
use ats_core::testing::pipeline::{PipelineApplicationFixture, insert_application};
use ats_core::testing::{backend_pid, insert_user, until_waiters_on};
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::http::StatusCode;
use common::{AuthApp, ORIGIN, call, send, session_for, test_secret_keys};
use serde_json::json;

const AUTHORIZE: &str = "/v1/me/calendar-connection/authorize";
const CONNECTION: &str = "/v1/me/calendar-connection";

/// A router with a client per provider that talks to `mock`.
fn router(app: &AuthApp, mock: &CalendarMock, secrets: Option<Arc<SecretKeys>>) -> Router {
    router_with(app, mock, secrets, &["google"])
}

fn router_with(
    app: &AuthApp,
    mock: &CalendarMock,
    secrets: Option<Arc<SecretKeys>>,
    providers: &[&str],
) -> Router {
    let wait = std::time::Duration::from_millis(300);
    router_waiting(app, mock, secrets, providers, wait)
}

fn router_waiting(
    app: &AuthApp,
    mock: &CalendarMock,
    secrets: Option<Arc<SecretKeys>>,
    providers: &[&str],
    lock_timeout: std::time::Duration,
) -> Router {
    mock.set_time(common::start_time());
    let lookup = lookup(mock);
    let mut state = AppState::new(app.pool.clone(), ats_core::testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            sessions: SessionSettings::default(),
            trusted_proxies: Vec::new(),
        });
    for provider in providers {
        let settings = match *provider {
            "google" => google::settings(&lookup),
            _ => microsoft::settings(&lookup),
        }
        .expect("settings")
        .expect("configured");
        let client = OAuthClient::new(settings, app.clock.clone()).expect("client");
        state = state.with_calendar_provider(Arc::new(client));
    }
    state.secrets = secrets;
    state.lock_timeout = lock_timeout;
    ats_api::app::router(state, LayerConfig::default())
}

/// The provider settings that point at `mock`.
fn lookup(mock: &CalendarMock) -> impl Fn(&str) -> Option<String> + use<> {
    let url = mock.url().to_owned();
    move |name| match name {
        "GOOGLE_OAUTH_BASE_URL"
        | "GOOGLE_CALENDAR_BASE_URL"
        | "MICROSOFT_LOGIN_BASE_URL"
        | "MICROSOFT_GRAPH_BASE_URL" => Some(url.clone()),
        "GOOGLE_OAUTH_CLIENT_ID" | "MICROSOFT_OAUTH_CLIENT_ID" => Some("client".to_owned()),
        "GOOGLE_OAUTH_CLIENT_SECRET" | "MICROSOFT_OAUTH_CLIENT_SECRET" => {
            Some(ats_calendar_mock::CLIENT_SECRET.to_owned())
        }
        _ => None,
    }
}

async fn owner(app: &AuthApp) -> String {
    let org = app
        .bootstrap("acme", "owner@acme.test", "correct horse battery staple")
        .await;
    session_for(&app.pool, org.organization_id, org.owner_id).await
}

/// The one cookie that authorize sets. 1.0.0 had no state cookie, so there is no old name to
/// clear beside it.
fn state_cookie(response: &common::TestResponse) -> &str {
    let mut values = response.headers.get_all("set-cookie").iter();
    let value = values.next().expect("a Set-Cookie header");
    assert!(values.next().is_none(), "one Set-Cookie header");
    value.to_str().expect("ascii")
}

async fn stored_requests(app: &AuthApp) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut tx = app.pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    sqlx::query_as("SELECT lookup_key, code_verifier FROM calendar_oauth_requests")
        .fetch_all(&mut *tx)
        .await
        .expect("requests")
}

#[tokio::test]
async fn authorize_sets_the_cookie_and_stores_one_request_without_a_secret_in_the_clear() {
    let app = AuthApp::new().await;
    let mock = CalendarMock::start().await.expect("mock");
    let router = router(&app, &mock, Some(test_secret_keys()));
    let token = owner(&app).await;

    let response = call(
        &router,
        "POST",
        AUTHORIZE,
        &token,
        Some(json!({"provider": "google"})),
    )
    .await;

    assert_eq!(response.status, StatusCode::OK, "{}", response.text);
    let cookie = state_cookie(&response);
    let (pair, attributes) = cookie.split_once("; ").expect("attributes");
    assert_eq!(
        attributes,
        "HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=600"
    );
    let value = pair
        .strip_prefix("__Host-veytor_calendar_oauth=")
        .expect("the calendar cookie");

    let url = response.json()["authorization_url"]
        .as_str()
        .expect("url")
        .to_owned();
    let url = reqwest::Url::parse(&url).expect("url");
    let parameter = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
            .unwrap_or_else(|| panic!("no {name}"))
    };
    assert_eq!(
        parameter("redirect_uri"),
        format!("{ORIGIN}/v1/calendar/oauth/callback")
    );
    assert_eq!(parameter("code_challenge_method"), "S256");
    assert_ne!(parameter("state"), parameter("nonce"));
    assert_ne!(parameter("state"), value);

    let requests = stored_requests(&app).await;
    assert_eq!(requests.len(), 1);
    let (lookup_key, verifier) = &requests[0];
    assert!(
        !lookup_key
            .windows(value.len())
            .any(|w| w == value.as_bytes())
    );
    assert_eq!(verifier.first(), Some(&1), "the encrypted layout");
}

#[tokio::test]
async fn authorize_stores_nothing_without_keys_or_a_client() {
    let app = AuthApp::new().await;
    let mock = CalendarMock::start().await.expect("mock");
    let token = owner(&app).await;

    let without_keys = router(&app, &mock, None);
    let response = call(
        &without_keys,
        "POST",
        AUTHORIZE,
        &token,
        Some(json!({"provider": "google"})),
    )
    .await;
    assert_eq!(
        response.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        response.text
    );
    assert!(response.text.contains("encryption-not-configured"));

    let with_keys = router(&app, &mock, Some(test_secret_keys()));
    let response = call(
        &with_keys,
        "POST",
        AUTHORIZE,
        &token,
        Some(json!({"provider": "microsoft"})),
    )
    .await;
    assert_eq!(
        response.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        response.text
    );
    assert!(response.text.contains("provider.not_configured"));

    assert!(stored_requests(&app).await.is_empty());
}

/// An authorization the browser has been through: the provider's redirect, not yet followed.
struct Pending {
    /// What `authorize` answered.
    authorized: String,
    cookie: String,
    /// The path and query of the callback.
    callback: String,
}

/// `authorize`, then the mock's page, which approves at once.
async fn begin(router: &Router, session: &str, provider: &str) -> Pending {
    let response = call(
        router,
        "POST",
        AUTHORIZE,
        session,
        Some(json!({ "provider": provider })),
    )
    .await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text);
    let cookie = state_cookie(&response).split(';').next().expect("a pair");
    let page = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client")
        .get(response.json()["authorization_url"].as_str().expect("url"))
        .send()
        .await
        .expect("the authorization page");
    let location = page.headers()["location"].to_str().expect("ascii");
    Pending {
        authorized: format!("{:?} {}", response.headers, response.text),
        cookie: cookie.to_owned(),
        callback: location
            .strip_prefix(ORIGIN)
            .expect("our redirect URI")
            .to_owned(),
    }
}

/// Follows the redirect with the session.
async fn follow(router: &Router, session: Option<&str>, pending: &Pending) -> common::TestResponse {
    let mut cookies = pending.cookie.clone();
    if let Some(session) = session {
        cookies = format!("{SESSION_COOKIE}={session}; {cookies}");
    }
    let request = Request::get(&pending.callback)
        .header("cookie", cookies)
        .body(Body::empty())
        .expect("a request");
    send(router, request).await
}

/// Follows the redirect, and returns the `result`.
async fn finish(router: &Router, session: Option<&str>, pending: &Pending) -> String {
    let response = follow(router, session, pending).await;
    assert_eq!(response.status, StatusCode::SEE_OTHER, "{}", response.text);
    assert!(response.set_cookie().contains("Max-Age=0"));
    response.headers["location"]
        .to_str()
        .expect("ascii")
        .strip_prefix("/settings/calendar?result=")
        .expect("the settings page")
        .to_owned()
}

async fn connect(router: &Router, session: &str, provider: &str) -> String {
    let pending = begin(router, session, provider).await;
    finish(router, Some(session), &pending).await
}

async fn connection(router: &Router, session: &str) -> serde_json::Value {
    let response = call(router, "GET", CONNECTION, session, None).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text);
    response.json()["connection"].clone()
}

async fn system_rows(app: &AuthApp, query: &str) -> Vec<String> {
    let mut tx = app.pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    sqlx::query_scalar(query)
        .fetch_all(&mut *tx)
        .await
        .expect("rows")
}

async fn system_execute(app: &AuthApp, query: &str) {
    let mut tx = app.pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    sqlx::query(query).execute(&mut *tx).await.expect("update");
    tx.commit().await.expect("commit");
}

async fn connections_stored(app: &AuthApp) -> usize {
    system_rows(app, "SELECT id::text FROM calendar_connections")
        .await
        .len()
}

async fn calendar_audit(app: &AuthApp) -> Vec<String> {
    system_rows(
        app,
        "SELECT action || ' ' || coalesce(details ->> 'by', '') FROM audit_logs
         WHERE action LIKE 'scheduling.calendar%' ORDER BY occurred_at, action DESC",
    )
    .await
}

struct Fixture {
    app: AuthApp,
    mock: CalendarMock,
    router: Router,
    organization: OrganizationId,
    owner: UserId,
    session: String,
}

async fn fixture() -> Fixture {
    let app = AuthApp::new().await;
    let mock = CalendarMock::start().await.expect("mock");
    let router = router_with(
        &app,
        &mock,
        Some(test_secret_keys()),
        &["google", "microsoft"],
    );
    let org = app
        .bootstrap("acme", "owner@acme.test", "correct horse battery staple")
        .await;
    let session = session_for(&app.pool, org.organization_id, org.owner_id).await;
    Fixture {
        app,
        mock,
        router,
        organization: org.organization_id,
        owner: org.owner_id,
        session,
    }
}

impl Fixture {
    /// A second member of the organization, signed in.
    async fn colleague(&self) -> (String, String) {
        let user = insert_user(
            &self.app.pool,
            self.organization,
            "colleague@acme.test",
            OrgRole::Member,
            None,
        )
        .await;
        let session = session_for(&self.app.pool, self.organization, user).await;
        (user.to_string(), session)
    }

    async fn needs_reconnect(&self) {
        system_execute(
            &self.app,
            "UPDATE calendar_connections
             SET status = 'needs_reconnect', status_reason = 'token_revoked',
                 revision = revision + 1",
        )
        .await;
    }
}

#[tokio::test]
async fn each_provider_connects_disconnects_and_stores_the_token_encrypted() {
    let f = fixture().await;
    for provider in ["google", "microsoft"] {
        assert_eq!(connect(&f.router, &f.session, provider).await, "connected");
        let shown = connection(&f.router, &f.session).await;
        assert_eq!(shown["provider"], provider);
        assert_eq!(shown["status"], "active");
        assert_eq!(shown["account_email"], "interviewer@mock.test");
        let sealed = system_rows(
            &f.app,
            "SELECT encode(substring(refresh_token FROM 1 FOR 1), 'hex')
             FROM calendar_connections",
        )
        .await;
        assert_eq!(sealed, ["01"], "the encrypted layout");

        let again = call(
            &f.router,
            "POST",
            AUTHORIZE,
            &f.session,
            Some(json!({ "provider": provider })),
        )
        .await;
        assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.text);

        let gone = call(&f.router, "DELETE", CONNECTION, &f.session, None).await;
        assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.text);
        assert!(connection(&f.router, &f.session).await.is_null());
    }
    assert_eq!(
        calendar_audit(&f.app).await.len(),
        4,
        "two connects and two disconnects"
    );
}

#[tokio::test]
async fn a_failed_callback_stores_nothing() {
    let f = fixture().await;
    for (fault, result) in [
        (Fault::Denied, "denied"),
        (Fault::MissingScope, "scope_missing"),
        (Fault::NoRefreshToken, "exchange_failed"),
        (Fault::WrongNonce, "exchange_failed"),
        (Fault::WrongAudience, "exchange_failed"),
        (Fault::BadSignature, "exchange_failed"),
    ] {
        f.mock.fail_next_authorization(fault);
        assert_eq!(
            connect(&f.router, &f.session, "google").await,
            result,
            "{fault:?}"
        );
    }
    let pending = begin(&f.router, &f.session, "google").await;
    f.mock.fail_next_token_request(500);
    assert_eq!(
        finish(&f.router, Some(&f.session), &pending).await,
        "exchange_failed"
    );
    let mut pending = {
        f.mock.fail_next_authorization(Fault::Denied);
        begin(&f.router, &f.session, "google").await
    };
    pending.callback = pending.callback.replace("access_denied", "server_error");
    assert_eq!(
        finish(&f.router, Some(&f.session), &pending).await,
        "exchange_failed",
        "only a user who declined is `denied`"
    );
    assert_eq!(connections_stored(&f.app).await, 0);
}

#[tokio::test]
async fn a_callback_that_cannot_store_still_redirects() {
    let f = fixture().await;
    let pending = begin(&f.router, &f.session, "google").await;
    let caller = Caller::new(&f).await;
    let mut holder = TenantTx::begin(&f.app.pool, &caller.scope)
        .await
        .expect("begin");
    lock_interviewers(&mut holder, &[f.owner])
        .await
        .expect("lock");

    assert_eq!(
        finish(&f.router, Some(&f.session), &pending).await,
        "exchange_failed"
    );
    holder.rollback().await.expect("rollback");
    assert_eq!(connections_stored(&f.app).await, 0);
}

#[tokio::test]
async fn a_database_error_in_the_callback_logs_no_row_value() {
    let logs = common::CapturedLogs::default();
    let _guard = logs.install();
    let f = fixture().await;
    // Longer than the column's `CHECK` allows, so PostgreSQL refuses the row.
    let email = format!("{}@mock.test", "a".repeat(320));
    f.mock.sign_in_as(Account {
        email: email.clone(),
        ..Account::new("interviewer@mock.test")
    });

    assert_eq!(
        connect(&f.router, &f.session, "google").await,
        "exchange_failed"
    );
    assert_eq!(connections_stored(&f.app).await, 0);
    let logged = logs.contents();
    assert!(logged.contains("the calendar callback failed"));
    assert!(!logged.contains(&email), "in a log line");
    // Its `DETAIL` is the whole row for a role that row-level security does not restrict.
    assert!(!logged.contains("PgDatabaseError"), "the debug form");
}

#[tokio::test]
async fn a_request_works_once_for_the_session_that_made_it_for_ten_minutes() {
    let f = fixture().await;
    let pending = begin(&f.router, &f.session, "google").await;

    assert_eq!(finish(&f.router, None, &pending).await, "expired");
    let other = session_for(&f.app.pool, f.organization, f.owner).await;
    assert_eq!(
        finish(&f.router, Some(&other), &pending).await,
        "invalid_state"
    );
    let (_, colleague) = f.colleague().await;
    assert_eq!(
        finish(&f.router, Some(&colleague), &pending).await,
        "invalid_state"
    );
    let without_cookie = Pending {
        authorized: String::new(),
        cookie: "unrelated=1".to_owned(),
        callback: pending.callback.clone(),
    };
    assert_eq!(
        finish(&f.router, Some(&f.session), &without_cookie).await,
        "invalid_state"
    );
    assert_eq!(connections_stored(&f.app).await, 0);

    assert_eq!(
        finish(&f.router, Some(&f.session), &pending).await,
        "connected"
    );
    assert_eq!(
        finish(&f.router, Some(&f.session), &pending).await,
        "invalid_state",
        "a replay"
    );

    call(&f.router, "DELETE", CONNECTION, &f.session, None).await;
    let late = begin(&f.router, &f.session, "google").await;
    f.app.clock.advance(std::time::Duration::from_secs(600));
    assert_eq!(finish(&f.router, Some(&f.session), &late).await, "expired");
    assert_eq!(connections_stored(&f.app).await, 0);
}

/// What happens while the code exchange is held (ADR 0023 A2).
#[derive(Debug)]
enum Meanwhile {
    SignOut,
    Deactivation,
    Disconnect,
}

#[tokio::test]
async fn a_sign_out_a_deactivation_or_a_disconnect_during_the_exchange_wins() {
    for meanwhile in [
        Meanwhile::SignOut,
        Meanwhile::Deactivation,
        Meanwhile::Disconnect,
    ] {
        let f = fixture().await;
        let pending = begin(&f.router, &f.session, "google").await;
        let mut hold = f.mock.hold_next_code_exchange();
        let during = async {
            hold.reached().await;
            match meanwhile {
                Meanwhile::SignOut => {
                    let out = common::sign_out(&f.router, Some(&f.session), Some(ORIGIN)).await;
                    assert_eq!(out.status, StatusCode::NO_CONTENT, "{}", out.text);
                }
                Meanwhile::Deactivation => {
                    system_execute(&f.app, "UPDATE users SET status = 'deactivated'").await;
                }
                Meanwhile::Disconnect => {
                    let gone = call(&f.router, "DELETE", CONNECTION, &f.session, None).await;
                    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.text);
                }
            }
            hold.release();
        };
        let (result, ()) = tokio::join!(finish(&f.router, Some(&f.session), &pending), during);
        assert_eq!(result, "expired", "{meanwhile:?}");
        assert_eq!(connections_stored(&f.app).await, 0, "{meanwhile:?}");
    }
}

#[tokio::test]
async fn one_calendar_serves_one_user() {
    let f = fixture().await;
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    let (user, colleague) = f.colleague().await;
    assert_eq!(
        connect(&f.router, &colleague, "google").await,
        "already_connected"
    );
    assert_eq!(connections_stored(&f.app).await, 1);

    // The same holds for a reconnect of an account that another user connected meanwhile.
    f.needs_reconnect().await;
    assert_eq!(connect(&f.router, &colleague, "google").await, "connected");
    assert_eq!(
        connect(&f.router, &f.session, "google").await,
        "already_connected"
    );

    let admin = format!("/v1/users/{user}/calendar-connection");
    let forbidden = call(&f.router, "DELETE", &admin, &colleague, None).await;
    assert_eq!(
        forbidden.status,
        StatusCode::FORBIDDEN,
        "{}",
        forbidden.text
    );
    let removed = call(&f.router, "DELETE", &admin, &f.session, None).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.text);
    assert!(connection(&f.router, &colleague).await.is_null());
    let unknown = call(
        &f.router,
        "DELETE",
        "/v1/users/00000000-0000-4000-8000-000000000000/calendar-connection",
        &f.session,
        None,
    )
    .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.text);
    assert!(
        calendar_audit(&f.app)
            .await
            .contains(&"scheduling.calendar_disconnected admin".to_owned())
    );
}

#[tokio::test]
async fn a_reconnect_keeps_the_row_only_for_the_same_account() {
    let f = fixture().await;
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    let first = connection(&f.router, &f.session).await["id"].clone();

    f.needs_reconnect().await;
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    assert_eq!(connection(&f.router, &f.session).await["id"], first);
    let revision = system_rows(&f.app, "SELECT revision::text FROM calendar_connections").await;
    assert_eq!(revision, ["3"]);

    f.needs_reconnect().await;
    f.mock.sign_in_as(Account::new("second@mock.test"));
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    let second = connection(&f.router, &f.session).await;
    assert_ne!(second["id"], first);
    assert_eq!(second["account_email"], "second@mock.test");
    let audit = calendar_audit(&f.app).await;
    assert!(audit.contains(&"scheduling.calendar_disconnected reconnect".to_owned()));
}

/// A candidate with an application that interviews can be booked for.
struct Booked {
    unit: BusinessUnitId,
    candidate: uuid::Uuid,
    application: PipelineApplicationFixture,
}

impl Fixture {
    async fn booked_candidate(&self) -> Booked {
        let unit = system_rows(&self.app, "SELECT id::text FROM business_units LIMIT 1")
            .await
            .remove(0);
        let unit = BusinessUnitId::from_uuid(unit.parse().expect("unit"));
        let now = jiff::Timestamp::now();
        let candidate = insert_candidate(
            &self.app.pool,
            self.organization,
            unit,
            self.owner,
            "Ada",
            "ada@example.test",
            now,
        )
        .await;
        let application = insert_application(
            &self.app.pool,
            self.organization,
            unit,
            candidate,
            self.owner,
            now,
        )
        .await;
        Booked {
            unit,
            candidate: candidate.as_uuid(),
            application,
        }
    }

    /// An interview of the owner on `account` that waits for a credential, at `hour` on a day
    /// far ahead, with a link of its own.
    async fn event(
        &self,
        booked: &Booked,
        id: uuid::Uuid,
        account: &str,
        hour: u8,
        connection: Option<&str>,
    ) {
        let link = uuid::Uuid::new_v4();
        let org = self.organization.as_uuid();
        let unit = booked.unit.as_uuid();
        let job = booked.application.job_id;
        let application = booked.application.application_id;
        let candidate = booked.candidate;
        let owner = self.owner.as_uuid();
        let end = hour + 1;
        let connection = connection.map_or("NULL".to_owned(), |id| format!("'{id}'"));
        system_execute(
            &self.app,
            &format!(
                "INSERT INTO scheduling_links
                    (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
                     stage_id, interviewer_user_id, title, duration_minutes, status, expires_at,
                     invitation_channel, invitation_delivery, created_by, created_at, updated_at)
                 VALUES ('{link}', '{org}', '{unit}', '{job}', '{application}', '{candidate}',
                         '{stage}', '{owner}', 'Interview', 60, 'completed',
                         '2100-01-01T00:00:00Z', 'email', 'sent', '{{}}', now(), now())",
                stage = booked.application.interview_stage_id,
            ),
        )
        .await;
        system_execute(
            &self.app,
            &format!(
                "INSERT INTO scheduled_events
                    (id, organization_id, business_unit_id, job_id, application_id, link_id,
                     candidate_id, interviewer_user_id, provider, provider_account_id,
                     connection_id, starts_at, ends_at, blocked_range, interviewer_time_zone,
                     candidate_time_zone, status, calendar_sync, calendar_sync_reason,
                     sync_operation, reminder_channel, confirmation_delivery, booked_at)
                 VALUES ('{id}', '{org}', '{unit}', '{job}', '{application}', '{link}',
                         '{candidate}', '{owner}', 'google', '{account}', {connection},
                         '2027-03-02T{hour:02}:00Z', '2027-03-02T{end:02}:00Z',
                         '[2027-03-02T{hour:02}:00Z,2027-03-02T{end:02}:00Z)', 'Etc/UTC',
                         'Etc/UTC', 'confirmed', 'failed', 'no_credential', 'create', 'email',
                         'pending', now())"
            ),
        )
        .await;
    }
}

/// Replacing an account locks the old connection's events and those that wait for the new one as
/// one set by ascending ID, the order of an erasure (ADR 0023 A4), so the two never deadlock.
#[tokio::test]
async fn replacing_an_account_and_an_erasure_do_not_deadlock() {
    const LOW: uuid::Uuid = uuid::Uuid::from_u128(1);
    const HIGH: uuid::Uuid = uuid::Uuid::from_u128(2);
    let f = fixture().await;
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    let old = connection(&f.router, &f.session).await["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let account = system_rows(
        &f.app,
        "SELECT provider_account_id FROM calendar_connections",
    )
    .await
    .remove(0);
    // The new account's ID, learnt by connecting it once.
    f.needs_reconnect().await;
    f.mock.sign_in_as(Account::new("second@mock.test"));
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    let second = system_rows(
        &f.app,
        "SELECT provider_account_id FROM calendar_connections",
    )
    .await
    .remove(0);
    system_execute(
        &f.app,
        &format!("UPDATE calendar_connections SET id = '{old}', provider_account_id = '{account}'"),
    )
    .await;

    let booked = f.booked_candidate().await;
    f.event(&booked, HIGH, &account, 10, Some(&old)).await;
    f.event(&booked, LOW, &second, 12, None).await;
    f.needs_reconnect().await;
    let pending = begin(&f.router, &f.session, "google").await;

    let mut holder = f.app.pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *holder)
        .await
        .expect("system access");
    sqlx::query("SELECT id FROM scheduled_events WHERE id = $1 FOR UPDATE")
        .bind(LOW)
        .execute(&mut *holder)
        .await
        .expect("lock");
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .expect("pid");

    // The erasure arrives first, so it gets the lowest event before the replacement does.
    let uri = format!(
        "/v1/business-units/{}/candidates/{}/erasure",
        booked.unit.as_uuid(),
        booked.candidate
    );
    let erasure = call(
        &f.router,
        "POST",
        &uri,
        &f.session,
        Some(json!({ "confirm": true })),
    );
    let replacement = async {
        until_waiters_on(&f.app.pool, pid, 1).await;
        let release = async {
            until_waiters_on(&f.app.pool, pid, 2).await;
            holder.commit().await.expect("commit");
        };
        tokio::join!(finish(&f.router, Some(&f.session), &pending), release).0
    };
    let (erased, result) = tokio::join!(erasure, replacement);

    assert_eq!(erased.status, StatusCode::OK, "{}", erased.text);
    assert_eq!(result, "connected");
}

#[tokio::test]
async fn a_reconnect_queues_the_events_that_waited_for_the_account_again() {
    let f = fixture().await;
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    let account = system_rows(
        &f.app,
        "SELECT provider_account_id FROM calendar_connections",
    )
    .await
    .remove(0);
    let interview = f.booked_candidate().await;
    f.event(&interview, uuid::Uuid::new_v4(), &account, 10, None)
        .await;

    f.needs_reconnect().await;
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");

    let state = system_rows(
        &f.app,
        "SELECT concat_ws(' ', calendar_sync, sync_generation::text) FROM scheduled_events",
    )
    .await;
    assert_eq!(state, ["pending 2"]);
    let queued = system_rows(
        &f.app,
        "SELECT count(*)::text FROM underway.task
         WHERE task_queue_name = 'scheduling.calendar_sync'",
    )
    .await;
    assert_eq!(queued, ["1"]);
}

/// What a later slice does around a provider call: reads the credential, calls, records.
struct Caller {
    scope: TenantScope,
    providers: CalendarProviders,
    keys: Arc<SecretKeys>,
}

impl Caller {
    async fn new(f: &Fixture) -> Self {
        let token = SessionToken::from_cookie_value(&f.session).expect("a token");
        let (session, _) = sessions::resolve(&f.app.pool, &token, common::start_time())
            .await
            .expect("resolve")
            .expect("a live session");
        let mut providers = CalendarProviders::default();
        for settings in [
            google::settings(lookup(&f.mock)),
            microsoft::settings(lookup(&f.mock)),
        ] {
            let settings = settings.expect("settings").expect("configured");
            let client = OAuthClient::new(settings, f.app.clock.clone()).expect("client");
            providers.insert(Arc::new(client));
        }
        Self {
            scope: *session.scope(),
            providers,
            keys: test_secret_keys(),
        }
    }

    fn context<'a>(&'a self, f: &'a Fixture) -> Context<'a> {
        Context {
            pool: &f.app.pool,
            providers: &self.providers,
            keys: Some(&self.keys),
            guard: Guard {
                clock: f.app.clock.as_ref(),
                lock_timeout: std::time::Duration::from_millis(300),
            },
            trace_id: None,
        }
    }

    async fn usable(&self, f: &Fixture) -> Option<Usable> {
        let mut tx = TenantTx::begin(&f.app.pool, &self.scope)
            .await
            .expect("begin");
        connections::usable(&mut tx, &self.keys, f.owner)
            .await
            .expect("read")
    }

    /// One call that refreshes the token, and what it answers.
    async fn call(&self, used: &Usable) -> Option<CalendarError> {
        let window = Interval {
            start: common::start_time(),
            end: common::start_time() + jiff::SignedDuration::from_hours(1),
        };
        self.providers
            .get(used.provider)
            .expect("configured")
            .free_busy(&used.credential, window)
            .await
            .err()
    }
}

#[tokio::test]
async fn a_refused_token_asks_for_a_reconnect_unless_one_happened_meanwhile() {
    let f = fixture().await;
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    let caller = Caller::new(&f).await;

    f.mock.revoke("interviewer@mock.test");
    let late = caller.usable(&f).await.expect("active");
    let refused = caller.call(&late).await;
    assert_eq!(
        refused,
        Some(CalendarError::NeedsReconnect {
            reason: ReconnectReason::TokenRevoked
        })
    );
    connections::record_call(caller.context(&f), &caller.scope, &late, refused)
        .await
        .expect("record");
    let shown = connection(&f.router, &f.session).await;
    assert_eq!(shown["status"], "needs_reconnect");
    assert_eq!(shown["status_reason"], "token_revoked");
    assert!(caller.usable(&f).await.is_none());
    assert!(
        calendar_audit(&f.app)
            .await
            .contains(&"scheduling.calendar_needs_reconnect ".to_owned())
    );

    // The same refusal arriving after a reconnect changes nothing.
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    connections::record_call(caller.context(&f), &caller.scope, &late, refused)
        .await
        .expect("record");
    assert_eq!(connection(&f.router, &f.session).await["status"], "active");
}

#[tokio::test]
async fn a_connection_write_waits_for_the_interviewer_lock() {
    let f = fixture().await;
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    let caller = Caller::new(&f).await;
    let mut holder = TenantTx::begin(&f.app.pool, &caller.scope)
        .await
        .expect("begin");
    lock_interviewers(&mut holder, &[f.owner])
        .await
        .expect("lock");

    let refused = connections::disconnect(
        caller.context(&f),
        &caller.scope,
        f.owner,
        Actor::User(f.owner),
        CalendarDisconnectedBy::User,
    )
    .await;

    assert!(
        matches!(refused, Err(ConnectError::Db(DbError::LockTimeout))),
        "{refused:?}"
    );
    holder.rollback().await.expect("rollback");
    assert_eq!(connections_stored(&f.app).await, 1);
}

#[tokio::test]
async fn no_token_code_or_verifier_reaches_a_log_an_answer_or_another_column() {
    let logs = common::CapturedLogs::default();
    let _guard = logs.install();
    let f = fixture().await;
    let pending = begin(&f.router, &f.session, "google").await;
    let code = pending
        .callback
        .split_once("code=")
        .and_then(|(_, rest)| rest.split('&').next())
        .expect("a code")
        .to_owned();
    let redirected = follow(&f.router, Some(&f.session), &pending).await;
    let caller = Caller::new(&f).await;
    let used = caller.usable(&f).await.expect("connected");
    let token = used.credential.refresh_token.expose().clone();
    let verifier = stored_verifier(&f).await;
    let shown = call(&f.router, "GET", CONNECTION, &f.session, None).await;

    let everything = "SELECT row_to_json(r)::text FROM calendar_oauth_requests r
         UNION ALL SELECT row_to_json(c)::text FROM calendar_connections c
         UNION ALL SELECT row_to_json(a)::text FROM audit_logs a";
    let mut stored = system_rows(&f.app, everything).await;
    assert!(
        stored.len() > 2,
        "a request, a connection and audit entries"
    );
    let gone = call(&f.router, "DELETE", CONNECTION, &f.session, None).await;
    stored.extend(system_rows(&f.app, everything).await);
    let stored = stored.join("\n");

    let answers = [
        pending.authorized,
        format!("{:?} {}", redirected.headers, redirected.text),
        format!("{:?} {}", shown.headers, shown.text),
        format!("{:?} {}", gone.headers, gone.text),
    ]
    .join("\n");
    let logged = logs.contents();
    assert!(!logged.is_empty(), "the capture works");
    for secret in [&code, &token, &verifier] {
        // `row_to_json` prints `bytea` as hex.
        for form in [secret.clone(), hex::encode(secret)] {
            assert!(!logged.contains(&form), "in a log line");
            assert!(!stored.contains(&form), "in a row");
            assert!(!answers.contains(&form), "in an answer");
        }
    }
}

/// The PKCE verifier of the one stored request, decrypted.
async fn stored_verifier(f: &Fixture) -> String {
    let mut tx = f.app.pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    let (id, sealed): (uuid::Uuid, Vec<u8>) =
        sqlx::query_as("SELECT id, code_verifier FROM calendar_oauth_requests")
            .fetch_one(&mut *tx)
            .await
            .expect("one request");
    let context = SecretContext {
        organization_id: f.organization,
        table: "calendar_oauth_requests",
        column: "code_verifier",
        row_id: Some(id),
    };
    let plain = test_secret_keys()
        .decrypt(&sealed, &context)
        .expect("decrypt");
    String::from_utf8(plain.expose().to_vec()).expect("ascii")
}

#[tokio::test]
async fn a_rotated_token_is_stored_without_a_new_revision() {
    let f = fixture().await;
    assert_eq!(
        connect(&f.router, &f.session, "microsoft").await,
        "connected"
    );
    let caller = Caller::new(&f).await;
    let used = caller.usable(&f).await.expect("active");
    let answer = caller.call(&used).await;
    connections::record_call(caller.context(&f), &caller.scope, &used, answer)
        .await
        .expect("record");

    let after = caller.usable(&f).await.expect("active");
    assert_eq!(after.revision, used.revision);
    assert_eq!(
        after.credential.token_version,
        used.credential.token_version + 1
    );
    assert_ne!(
        after.credential.refresh_token.expose(),
        used.credential.refresh_token.expose()
    );
}

#[tokio::test]
async fn a_token_copied_to_another_organizations_row_does_not_decrypt() {
    let f = fixture().await;
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    let other = f
        .app
        .bootstrap(
            "globex",
            "owner@globex.test",
            "correct horse battery staple",
        )
        .await;
    system_execute(
        &f.app,
        &format!(
            "INSERT INTO calendar_connections
                 (id, organization_id, user_id, provider, provider_account_id, account_email,
                  refresh_token, granted_scopes, status, revision, token_version, created_at,
                  updated_at)
             SELECT gen_random_uuid(), '{}', '{}', provider, provider_account_id, account_email,
                    refresh_token, granted_scopes, status, revision, token_version, created_at,
                    updated_at
             FROM calendar_connections",
            other.organization_id, other.owner_id
        ),
    )
    .await;
    let theirs = Fixture {
        organization: other.organization_id,
        owner: other.owner_id,
        session: session_for(&f.app.pool, other.organization_id, other.owner_id).await,
        ..f
    };
    let caller = Caller::new(&theirs).await;

    assert!(caller.usable(&theirs).await.is_none());
}

/// Whether the provider still honours the refresh token that `used` holds. A new client has no
/// cached access token, so it must refresh.
async fn granted(f: &Fixture, used: &Usable) -> bool {
    match Caller::new(f).await.call(used).await {
        Some(CalendarError::NeedsReconnect { .. }) => false,
        None => true,
        other => panic!("{other:?} from a provider at {}", f.mock.url()),
    }
}

#[tokio::test]
async fn a_disconnect_revokes_the_grant_at_google() {
    let f = fixture().await;
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    let caller = Caller::new(&f).await;
    let used = caller.usable(&f).await.expect("active");
    assert!(granted(&f, &used).await);

    call(&f.router, "DELETE", CONNECTION, &f.session, None).await;

    assert!(!granted(&f, &used).await);
}

#[tokio::test]
async fn a_grant_that_another_organization_holds_is_revoked_by_the_last_disconnect() {
    let f = fixture().await;
    let other = f
        .app
        .bootstrap(
            "globex",
            "owner@globex.test",
            "correct horse battery staple",
        )
        .await;
    let theirs = session_for(&f.app.pool, other.organization_id, other.owner_id).await;
    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    assert_eq!(connect(&f.router, &theirs, "google").await, "connected");
    let caller = Caller::new(&f).await;
    let used = caller.usable(&f).await.expect("active");

    call(&f.router, "DELETE", CONNECTION, &f.session, None).await;
    assert!(granted(&f, &used).await, "the other organization");

    call(&f.router, "DELETE", CONNECTION, &theirs, None).await;
    assert!(!granted(&f, &used).await);
}

#[tokio::test]
async fn a_disconnect_stands_when_the_token_cannot_be_revoked() {
    let logs = common::CapturedLogs::default();
    let _guard = logs.install();
    let f = fixture().await;

    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    f.mock.fail_next_revocation(503);
    let gone = call(&f.router, "DELETE", CONNECTION, &f.session, None).await;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.text);
    assert_eq!(connections_stored(&f.app).await, 0);
    assert!(logs.contents().contains("a calendar token was not revoked"));

    assert_eq!(connect(&f.router, &f.session, "google").await, "connected");
    let without_keys = router(&f.app, &f.mock, None);
    let gone = call(&without_keys, "DELETE", CONNECTION, &f.session, None).await;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.text);
    assert_eq!(connections_stored(&f.app).await, 0);
    assert!(
        logs.contents()
            .contains("a removed calendar token did not decrypt")
    );
}

#[tokio::test]
async fn an_api_key_gets_no_calendar_connection_operation() {
    let f = fixture().await;
    let created = call(
        &f.router,
        "POST",
        "/v1/api-keys",
        &f.session,
        Some(json!({ "name": "sync", "grant": { "role": "admin" } })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let key = created.json()["key"].as_str().expect("a key").to_owned();

    for (method, uri, body) in [
        ("GET", CONNECTION, None),
        ("DELETE", CONNECTION, None),
        ("POST", AUTHORIZE, Some(json!({ "provider": "google" }))),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .expect("a request");
        let refused = send(&f.router, request).await;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "{method} {uri}: {}",
            refused.text
        );
    }
}

#[tokio::test]
async fn a_late_refusal_never_marks_the_token_that_another_call_rotated() {
    let f = fixture().await;
    assert_eq!(
        connect(&f.router, &f.session, "microsoft").await,
        "connected"
    );
    let caller = Caller::new(&f).await;
    let first = caller.usable(&f).await.expect("active");
    let second = caller.usable(&f).await.expect("active");
    let answer = caller.call(&first).await;
    caller.call(&second).await;
    connections::record_call(caller.context(&f), &caller.scope, &first, answer)
        .await
        .expect("record");

    let refused = Some(CalendarError::NeedsReconnect {
        reason: ReconnectReason::TokenRevoked,
    });
    connections::record_call(caller.context(&f), &caller.scope, &second, refused)
        .await
        .expect("record");

    assert_eq!(connection(&f.router, &f.session).await["status"], "active");
}

/// Off the slot grid, so that no slot start of an answer can equal them.
const BUSY_TIMES: [&str; 2] = ["09:47:00", "10:29:00"];

/// A pool of three: the owner on Google, a second admin on Microsoft, and a third who has no
/// calendar. All work Tuesdays 09:00 to 12:00 UTC with no buffer.
struct Panel {
    f: Fixture,
    /// The pool's availability, without a query.
    url: String,
    google: UserId,
    microsoft: UserId,
    unconnected: UserId,
}

async fn panel() -> Panel {
    let f = fixture().await;
    let unit = ats_core::testing::create_business_unit(&f.app.pool, f.organization, "Sales").await;
    let mut users = vec![(f.owner, f.session.clone())];
    for email in ["mia@mock.test", "noa@acme.test"] {
        let user = insert_user(&f.app.pool, f.organization, email, OrgRole::Admin, None).await;
        let session = session_for(&f.app.pool, f.organization, user).await;
        users.push((user, session));
    }
    let preferences = json!({
        "time_zone": "Etc/UTC",
        "weekly_hours": { "tue": [{ "start": "09:00", "end": "12:00" }] },
        "buffer_minutes": 0,
    });
    for (_, session) in &users {
        let saved = call(
            &f.router,
            "PUT",
            "/v1/me/scheduling-preferences",
            session,
            Some(preferences.clone()),
        )
        .await;
        assert_eq!(saved.status, StatusCode::OK, "{}", saved.text);
    }
    assert_eq!(connect(&f.router, &users[0].1, "google").await, "connected");
    f.mock.sign_in_as(Account::new("mia@mock.test"));
    assert_eq!(
        connect(&f.router, &users[1].1, "microsoft").await,
        "connected"
    );
    let pools = format!("/v1/business-units/{}/interviewer-pools", unit.as_uuid());
    let members: Vec<String> = users.iter().map(|(user, _)| user.to_string()).collect();
    let created = call(
        &f.router,
        "POST",
        &pools,
        &f.session,
        Some(json!({ "name": "Panel", "allocation": "round_robin", "member_user_ids": members })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    let url = format!(
        "{pools}/{}/availability",
        created.json()["id"].as_str().expect("an ID")
    );
    Panel {
        url,
        google: users[0].0,
        microsoft: users[1].0,
        unconnected: users[2].0,
        f,
    }
}

impl Panel {
    async fn preview(&self, query: &str) -> common::TestResponse {
        let url = format!("{}?{query}", self.url);
        call(&self.f.router, "GET", &url, &self.f.session, None).await
    }

    /// Tuesday 2026-12-01, 60-minute slots.
    async fn tuesday(&self) -> serde_json::Value {
        let response = self
            .preview("from=2026-12-01T00:00:00Z&to=2026-12-02T00:00:00Z&duration_minutes=60")
            .await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.text);
        response.json()
    }
}

fn eligibilities(preview: &serde_json::Value) -> Vec<(String, String, u64)> {
    preview["members"]
        .as_array()
        .expect("members")
        .iter()
        .map(|member| {
            (
                member["user"]["id"].as_str().expect("id").to_owned(),
                member["eligibility"].as_str().expect("state").to_owned(),
                member["slot_count"].as_u64().expect("count"),
            )
        })
        .collect()
}

#[tokio::test]
async fn the_preview_shows_who_is_free_and_nothing_of_the_calendars() {
    let panel = panel().await;
    panel.f.mock.add_busy(
        "interviewer@mock.test",
        [ats_calendar_mock::BusyBlock {
            start: "2026-12-01T09:47:00Z".parse().expect("an instant"),
            end: "2026-12-01T10:29:00Z".parse().expect("an instant"),
            status: None,
        }],
    );

    let preview = panel.tuesday().await;

    let (google, microsoft, unconnected) = (
        panel.google.to_string(),
        panel.microsoft.to_string(),
        panel.unconnected.to_string(),
    );
    // Google's owner is busy until 10:29, so 10:30, 10:45, and 11:00 remain.
    assert_eq!(
        eligibilities(&preview),
        [
            (google.clone(), "eligible".to_owned(), 3),
            (microsoft.clone(), "eligible".to_owned(), 9),
            (unconnected, "not_connected".to_owned(), 0),
        ]
    );
    let slots = preview["slots"].as_array().expect("slots");
    assert_eq!(slots.len(), 9);
    assert_eq!(
        slots[0],
        json!({ "starts_at": "2026-12-01T09:00:00Z", "user_ids": [microsoft] })
    );
    assert_eq!(
        slots[6],
        json!({ "starts_at": "2026-12-01T10:30:00Z", "user_ids": [google, microsoft] })
    );
    for time in BUSY_TIMES {
        assert!(!preview.to_string().contains(time));
    }
    assert!(!preview.to_string().contains("busy"));
}

#[tokio::test]
async fn a_member_whose_provider_fails_is_unavailable_and_the_others_are_still_shown() {
    let logs = common::CapturedLogs::default();
    let _guard = logs.install();
    let panel = panel().await;
    panel.f.mock.answer_next_calendar_request(
        "interviewer@mock.test",
        503,
        json!({ "error": { "code": 503 } }),
    );

    let preview = panel.tuesday().await;

    let states = eligibilities(&preview);
    assert_eq!(states[0].1, "provider_unavailable");
    assert_eq!(states[0].2, 0);
    assert_eq!((states[1].1.as_str(), states[1].2), ("eligible", 9));
    let logged = logs.contents();
    assert!(logged.contains("free/busy was not read"), "{logged}");
    for secret in ["mock-access", "mock-refresh"] {
        assert!(!logged.contains(secret), "{secret} in a log");
    }
}

#[tokio::test]
async fn a_token_the_preview_finds_revoked_asks_for_a_reconnect() {
    let panel = panel().await;
    panel.f.mock.revoke("interviewer@mock.test");

    let preview = panel.tuesday().await;

    assert_eq!(eligibilities(&preview)[0].1, "needs_reconnect");
    let shown = connection(&panel.f.router, &panel.f.session).await;
    assert_eq!(shown["status"], "needs_reconnect");
}

#[tokio::test]
async fn a_window_over_336_hours_is_refused_before_any_provider_call() {
    let panel = panel().await;
    let calls = || panel.f.mock.calendar_requests().len();
    for (query, pointer) in [
        (
            "from=2026-12-01T00:00:00Z&to=2026-12-15T00:00:01Z&duration_minutes=60",
            "/to",
        ),
        (
            "from=2026-12-01T00:00:00Z&to=2026-12-01T00:00:00Z&duration_minutes=60",
            "/to",
        ),
        (
            "from=tomorrow&to=2026-12-02T00:00:00Z&duration_minutes=60",
            "/from",
        ),
        (
            "from=2026-12-01T00:00:00Z&to=2026-12-02T00:00:00Z&duration_minutes=14",
            "/duration_minutes",
        ),
        (
            "from=2026-12-01T00:00:00Z&to=2026-12-02T00:00:00Z&duration_minutes=241",
            "/duration_minutes",
        ),
    ] {
        let refused = panel.preview(query).await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{query}");
        assert_eq!(refused.json()["errors"][0]["pointer"], pointer, "{query}");
    }
    assert_eq!(calls(), 0);

    let longest = panel
        .preview("from=2026-12-01T00:00:00Z&to=2026-12-15T00:00:00Z&duration_minutes=60")
        .await;
    assert_eq!(longest.status, StatusCode::OK, "{}", longest.text);
    assert!(calls() > 0);
}

#[tokio::test]
async fn the_preview_needs_scheduling_read_in_the_pools_own_organization() {
    let panel = panel().await;
    let query = "from=2026-12-01T00:00:00Z&to=2026-12-02T00:00:00Z&duration_minutes=60";
    let url = format!("{}?{query}", panel.url);
    let app = &panel.f.app;
    let plain = insert_user(
        &app.pool,
        panel.f.organization,
        "eve@acme.test",
        OrgRole::Member,
        None,
    )
    .await;
    let plain = session_for(&app.pool, panel.f.organization, plain).await;
    let refused = call(&panel.f.router, "GET", &url, &plain, None).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text);
    assert_eq!(refused.json()["type"], "urn:talvoro:problem:forbidden");

    let (other, _) = ats_core::testing::create_organization(&app.pool, "globex").await;
    let outsider = insert_user(&app.pool, other, "o@globex.test", OrgRole::Owner, None).await;
    let outsider = session_for(&app.pool, other, outsider).await;
    let unseen = call(&panel.f.router, "GET", &url, &outsider, None).await;
    assert_eq!(unseen.status, StatusCode::NOT_FOUND, "{}", unseen.text);
    assert!(panel.f.mock.calendar_requests().is_empty());
}

// Removing another user's connection follows the rules of a user change (spec §6.2, §7.3), and a
// deactivation removes the connection.

#[derive(Debug, Clone, Copy)]
enum As {
    Owner,
    Admin,
    Key,
}

impl Fixture {
    async fn user(&self, email: &str, role: OrgRole) -> (UserId, String) {
        let user = insert_user(&self.app.pool, self.organization, email, role, None).await;
        let session = session_for(&self.app.pool, self.organization, user).await;
        (user, session)
    }

    async fn admin_key(&self) -> String {
        let created = call(
            &self.router,
            "POST",
            "/v1/api-keys",
            &self.session,
            Some(json!({ "name": "sync", "grant": { "role": "admin" } })),
        )
        .await;
        assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
        created.json()["key"].as_str().expect("a key").to_owned()
    }

    async fn stored_connection(&self, user: UserId) {
        system_execute(
            &self.app,
            &format!(
                "INSERT INTO calendar_connections (id, organization_id, user_id, provider,
                     provider_account_id, refresh_token, granted_scopes, status, revision,
                     token_version, created_at, updated_at)
                 VALUES (gen_random_uuid(), '{}', '{user}', 'google', '{user}', '\\x01', '{{}}',
                     'active', 1, 1, now(), now())",
                self.organization
            ),
        )
        .await;
    }

    async fn has_connection(&self, user: UserId) -> bool {
        !system_rows(
            &self.app,
            &format!("SELECT id::text FROM calendar_connections WHERE user_id = '{user}'"),
        )
        .await
        .is_empty()
    }
}

async fn with_key(router: &Router, key: &str, method: &str, uri: &str) -> common::TestResponse {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {key}"))
        .body(Body::empty())
        .expect("a request");
    send(router, request).await
}

fn removal_of(user: UserId) -> String {
    format!("/v1/users/{user}/calendar-connection")
}

fn deactivation_of(user: UserId) -> String {
    format!("/v1/users/{user}/deactivate")
}

#[tokio::test]
async fn removing_a_connection_needs_the_rights_over_the_target() {
    let f = fixture().await;
    let key = f.admin_key().await;
    let (_, admin) = f.user("admin@acme.test", OrgRole::Admin).await;
    let cases = [
        (As::Admin, OrgRole::Owner, StatusCode::FORBIDDEN),
        (As::Key, OrgRole::Owner, StatusCode::FORBIDDEN),
        (As::Key, OrgRole::Admin, StatusCode::FORBIDDEN),
        (As::Key, OrgRole::Member, StatusCode::NO_CONTENT),
        (As::Owner, OrgRole::Owner, StatusCode::NO_CONTENT),
        (As::Admin, OrgRole::Admin, StatusCode::NO_CONTENT),
        (As::Admin, OrgRole::Member, StatusCode::NO_CONTENT),
    ];
    for (n, (caller, role, expected)) in cases.into_iter().enumerate() {
        let (target, _) = f.user(&format!("target{n}@acme.test"), role).await;
        f.stored_connection(target).await;
        let uri = removal_of(target);
        let response = match caller {
            As::Owner => call(&f.router, "DELETE", &uri, &f.session, None).await,
            As::Admin => call(&f.router, "DELETE", &uri, &admin, None).await,
            As::Key => with_key(&f.router, &key, "DELETE", &uri).await,
        };
        let case = format!("{caller:?} on {role:?}: {}", response.text);
        assert_eq!(response.status, expected, "{case}");
        assert_eq!(
            f.has_connection(target).await,
            expected == StatusCode::FORBIDDEN,
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_member_promoted_to_owner_before_the_lock_keeps_the_connection() {
    let f = fixture().await;
    let (_, admin) = f.user("admin@acme.test", OrgRole::Admin).await;
    let (target, _) = f.user("member@acme.test", OrgRole::Member).await;
    f.stored_connection(target).await;
    let caller = Caller::new(&f).await;
    let mut holder = TenantTx::begin(&f.app.pool, &caller.scope)
        .await
        .expect("begin");
    repo::organizations::lock(&mut holder).await.expect("lock");
    let pid = backend_pid(&mut holder).await;

    let router = patient_router(&f);
    let uri = removal_of(target);
    let meanwhile = async {
        until_waiters_on(&f.app.pool, pid, 1).await;
        system_execute(
            &f.app,
            &format!("UPDATE users SET org_role = 'owner' WHERE id = '{target}'"),
        )
        .await;
        holder.commit().await.expect("commit");
    };
    let (response, ()) = tokio::join!(call(&router, "DELETE", &uri, &admin, None), meanwhile);

    assert_eq!(response.status, StatusCode::FORBIDDEN, "{}", response.text);
    assert!(f.has_connection(target).await);
}

/// The fixture's router with a lock wait long enough to be held on purpose.
fn patient_router(f: &Fixture) -> Router {
    router_waiting(
        &f.app,
        &f.mock,
        Some(test_secret_keys()),
        &["google"],
        std::time::Duration::from_secs(60),
    )
}

async fn pending_requests(f: &Fixture) -> usize {
    stored_requests(&f.app).await.len()
}

/// A member with a connection that needs a reconnect, and a reconnect not yet completed.
async fn member_reconnecting(f: &Fixture) -> UserId {
    let (member, session) = f.user("member@acme.test", OrgRole::Member).await;
    assert_eq!(connect(&f.router, &session, "google").await, "connected");
    f.needs_reconnect().await;
    begin(&f.router, &session, "google").await;
    member
}

#[tokio::test]
async fn a_deactivation_removes_the_connection_and_revokes_its_token() {
    for provider_fails in [false, true] {
        let logs = common::CapturedLogs::default();
        let _guard = logs.install();
        let f = fixture().await;
        let member = member_reconnecting(&f).await;
        assert_eq!(pending_requests(&f).await, 2);
        if provider_fails {
            f.mock.fail_next_revocation(503);
        }

        let done = call(
            &f.router,
            "POST",
            &deactivation_of(member),
            &f.session,
            None,
        )
        .await;

        assert_eq!(done.status, StatusCode::OK, "{}", done.text);
        assert_eq!(done.json()["status"], "deactivated");
        assert_eq!(connections_stored(&f.app).await, 0);
        // The used request of the first connect goes too: no request of this user stays.
        assert_eq!(pending_requests(&f).await, 0);
        assert_eq!(
            calendar_audit(&f.app)
                .await
                .iter()
                .filter(|row| *row == "scheduling.calendar_disconnected admin")
                .count(),
            1
        );
        assert_eq!(f.mock.revocations(), 1);
        assert_eq!(
            logs.contents().contains("a calendar token was not revoked"),
            provider_fails
        );

        let back = format!("/v1/users/{member}/reactivate");
        let back = call(&f.router, "POST", &back, &f.session, None).await;
        assert_eq!(back.status, StatusCode::OK, "{}", back.text);
        assert_eq!(connections_stored(&f.app).await, 0);
    }
}

/// The revocation calls a provider, and a client may leave while it does.
#[tokio::test]
async fn a_deactivation_is_logged_even_when_the_client_leaves_during_the_revocation() {
    let logs = common::CapturedLogs::default();
    let _guard = logs.install();
    let f = fixture().await;
    let member = member_reconnecting(&f).await;
    let mut hold = f.mock.hold_next_revocation();
    let uri = deactivation_of(member);

    tokio::select! {
        done = call(&f.router, "POST", &uri, &f.session, None) => {
            panic!("answered before the revocation: {}", done.text)
        }
        () = hold.reached() => {}
    }

    assert!(logs.contents().contains("team.user.deactivated"));
    hold.release();
}

#[tokio::test]
async fn a_refused_deactivation_removes_nothing() {
    let f = fixture().await;
    let key = f.admin_key().await;
    let (_, admin) = f.user("admin@acme.test", OrgRole::Admin).await;
    f.stored_connection(f.owner).await;
    let uri = deactivation_of(f.owner);

    // The caller's own account, then an admin and a key on an owner, then the last active owner.
    let own = call(&f.router, "POST", &uri, &f.session, None).await;
    assert_eq!(own.status, StatusCode::CONFLICT, "{}", own.text);
    let by_admin = call(&f.router, "POST", &uri, &admin, None).await;
    assert_eq!(by_admin.status, StatusCode::FORBIDDEN, "{}", by_admin.text);
    let by_key = with_key(&f.router, &key, "POST", &uri).await;
    assert_eq!(by_key.status, StatusCode::FORBIDDEN, "{}", by_key.text);

    assert!(f.has_connection(f.owner).await);
    assert!(calendar_audit(&f.app).await.is_empty());
}

#[tokio::test]
async fn a_deactivation_that_commits_during_the_code_exchange_leaves_no_connection() {
    let f = fixture().await;
    let (member, session) = f.user("member@acme.test", OrgRole::Member).await;
    let pending = begin(&f.router, &session, "google").await;
    let mut hold = f.mock.hold_next_code_exchange();
    let uri = deactivation_of(member);
    let during = async {
        hold.reached().await;
        let done = call(&f.router, "POST", &uri, &f.session, None).await;
        assert_eq!(done.status, StatusCode::OK, "{}", done.text);
        hold.release();
    };

    let (result, ()) = tokio::join!(finish(&f.router, Some(&session), &pending), during);

    assert_eq!(result, "expired");
    assert_eq!(connections_stored(&f.app).await, 0);
}

#[tokio::test]
async fn a_deactivation_that_waits_for_the_final_store_removes_what_it_stored() {
    let f = fixture().await;
    let (member, session) = f.user("member@acme.test", OrgRole::Member).await;
    let router = patient_router(&f);
    let pending = begin(&router, &session, "google").await;
    let caller = Caller::new(&f).await;
    let mut holder = TenantTx::begin(&f.app.pool, &caller.scope)
        .await
        .expect("begin");
    lock_interviewers(&mut holder, &[member])
        .await
        .expect("lock");
    let pid = backend_pid(&mut holder).await;

    let uri = deactivation_of(member);
    let (result, done, ()) = tokio::join!(
        finish(&router, Some(&session), &pending),
        async {
            // The store holds the user's row and waits for the interviewer lock.
            until_waiters_on(&f.app.pool, pid, 1).await;
            call(&router, "POST", &uri, &f.session, None).await
        },
        async {
            // The deactivation waits behind the store.
            until_waiters_on(&f.app.pool, pid, 2).await;
            holder.rollback().await.expect("rollback");
        }
    );

    assert_eq!(result, "connected");
    assert_eq!(done.status, StatusCode::OK, "{}", done.text);
    assert_eq!(connections_stored(&f.app).await, 0);
    assert_eq!(f.mock.revocations(), 1);
}
