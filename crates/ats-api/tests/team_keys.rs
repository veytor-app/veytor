//! ATS-001 S8a3, team routes for API keys (spec §6.2 P16, §7.5, S8a items 5 to 8, 11, 12, 14) on
//! a real PostgreSQL 17 database:
//!
//! - an organization-wide `admin` key manages `member` users and `member` invitations and never
//!   grants organization-wide power;
//! - every guarded write re-reads its caller under the organization lock;
//! - an invitation email is never sent under that lock, and a failed send changes nothing.
//!
//! The competing writes hold the organization lock in a separate transaction, and the test
//! observes the request waiting for it (`pg_blocking_pids`), never a sleep.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::email::EmailSender;
use ats_core::ids::UserId;
use ats_core::repo;
use ats_core::testing;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};

use common::team::{self, HoldingSender, Org, assert_problem};
use common::{AuthApp, CapturedLogs, TestResponse};

struct Fx {
    app: AuthApp,
    mail: Arc<HoldingSender>,
    org: Org,
    slug: String,
    /// An admin user with a session.
    admin: UserId,
    admin_token: String,
    /// The organization-wide admin key, created by the owner.
    key: String,
    key_id: String,
}

impl Fx {
    async fn new(slug: &str) -> Self {
        let mail = HoldingSender::new();
        let app = AuthApp::with_email(mail.clone() as Arc<dyn EmailSender>).await;
        Self::on(app, mail, slug).await
    }

    async fn on(app: AuthApp, mail: Arc<HoldingSender>, slug: &str) -> Self {
        logs();
        let org = team::org(&app, slug).await;
        let admin = testing::insert_user(
            &app.pool,
            org.id,
            &format!("admin@{slug}.example"),
            OrgRole::Admin,
            None,
        )
        .await;
        let admin_token = common::session_for(&app.pool, org.id, admin).await;
        let (key_id, key) = create_key(&app, &org.owner_token, json!({ "role": "admin" })).await;
        Self {
            app,
            mail,
            org,
            slug: slug.to_owned(),
            admin,
            admin_token,
            key,
            key_id,
        }
    }

    /// A request with this fixture's admin key: no cookie and no `Origin`, as a valid key needs.
    async fn key(&self, method: &str, uri: &str, body: Option<Value>) -> TestResponse {
        key_request(&self.app, &self.key, method, uri, body).await
    }

    async fn session(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> TestResponse {
        common::call(&self.app.router, method, uri, token, body).await
    }

    fn address(&self, local: &str) -> String {
        format!("{local}@{}.example", self.slug)
    }

    async fn member(&self, local: &str) -> UserId {
        let user = testing::insert_user(
            &self.app.pool,
            self.org.id,
            &self.address(local),
            OrgRole::Member,
            None,
        )
        .await;
        testing::insert_membership(
            &self.app.pool,
            self.org.id,
            user,
            self.org.unit,
            BusinessUnitRole::Recruiter,
        )
        .await;
        user
    }

    async fn pending(&self) -> Vec<Value> {
        let listed = self
            .session(&self.org.owner_token, "GET", "/v1/invitations", None)
            .await;
        assert_eq!(listed.status, 200, "{}", listed.text);
        listed.json()["invitations"].as_array().unwrap().clone()
    }

    async fn pending_for(&self, email: &str) -> Vec<Value> {
        self.pending()
            .await
            .into_iter()
            .filter(|invitation| invitation["email"] == email)
            .collect()
    }

    /// The first column of `sql` as text, run as this organization (row-level security applies);
    /// `$1` is the organization's ID.
    async fn rows(&self, sql: &str) -> Vec<String> {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.id.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        let rows = sqlx::query_scalar(sql)
            .bind(self.org.id.as_uuid())
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        rows
    }

    /// Every invitation row: ID, address, role, token hash, times, and status.
    async fn invitations_state(&self) -> Vec<String> {
        self.rows(
            "SELECT concat_ws('|', id, email, org_role, encode(token_hash, 'hex'), sent_at,
                    expires_at, accepted_at, revoked_at)
             FROM invitations WHERE organization_id = $1 ORDER BY created_at, id",
        )
        .await
    }

    /// Everything a refused request must leave as it was: invitation rows, users, memberships,
    /// and live sessions.
    async fn snapshot(&self) -> String {
        let invitations = self.invitations_state().await;
        let users = self
            .rows(
                "SELECT concat_ws('|', id, display_name, org_role, status) FROM users
                 WHERE organization_id = $1 ORDER BY id",
            )
            .await;
        let memberships = self
            .rows(
                "SELECT concat_ws('|', user_id, business_unit_id, role)
                 FROM business_unit_memberships WHERE organization_id = $1
                 ORDER BY user_id, business_unit_id",
            )
            .await;
        let sessions = self
            .rows(
                "SELECT concat_ws('|', id, last_seen_at, revoked_at) FROM sessions
                 WHERE organization_id = $1 ORDER BY id",
            )
            .await;
        assert!(
            !users.is_empty(),
            "the snapshot reads the organization's rows"
        );
        format!("{invitations:?}\n{users:?}\n{memberships:?}\n{sessions:?}")
    }

    async fn last_used(&self) -> Option<String> {
        let id = self.key_id.clone();
        let rows = self
            .rows(&format!(
                "SELECT coalesce(last_used_at::text, '-') FROM api_keys
                 WHERE organization_id = $1 AND id = '{id}'"
            ))
            .await;
        rows.into_iter().next().filter(|at| at != "-")
    }

    /// Locks the organization row in a separate transaction, as a competing team write does.
    async fn hold_organization(&self) -> (ats_core::tenancy::TenantTx, i32) {
        let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
        repo::organizations::lock(&mut tx).await.unwrap();
        let pid = testing::backend_pid(&mut tx).await;
        (tx, pid)
    }

    /// A request as the key or as the admin session.
    async fn via(&self, via: Via, method: &str, uri: &str, body: Option<Value>) -> TestResponse {
        match via {
            Via::Key => self.key(method, uri, body).await,
            Via::Admin => self.session(&self.admin_token, method, uri, body).await,
        }
    }

    /// The token of the last email the double received.
    fn last_token(&self) -> String {
        self.mail.received().pop().expect("an email").token()
    }

    async fn accepts(&self, token: &str) -> bool {
        team::lookup(&self.app, token).await.status == 200
    }

    async fn is_dead(&self, token: &str) {
        assert_problem(&team::lookup(&self.app, token).await, 400, "invalid-token");
    }
}

#[derive(Debug, Clone, Copy)]
enum Via {
    Key,
    Admin,
}

const BOTH: [Via; 2] = [Via::Key, Via::Admin];

/// Awaits `future` for one second: a refused request must not wait for a held lock.
async fn quickly<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(1), future)
        .await
        .expect("a request that needs no lock returns while the organization is locked")
}

/// A user's row, memberships, and sessions, as text rows ordered by kind.
async fn target_state(fx: &Fx, target: UserId) -> Vec<String> {
    fx.rows(&format!(
        "SELECT concat_ws('|', 'user', org_role, display_name, status) FROM users
           WHERE organization_id = $1 AND id = '{target}'
         UNION ALL
         SELECT concat_ws('|', 'membership', business_unit_id, role)
           FROM business_unit_memberships
           WHERE organization_id = $1 AND user_id = '{target}'
         UNION ALL
         SELECT concat_ws('|', 'session', id, revoked_at) FROM sessions
           WHERE organization_id = $1 AND user_id = '{target}'
         ORDER BY 1"
    ))
    .await
}

/// The write of `write` on `target` with the fixture's admin key.
async fn user_write(fx: &Fx, write: &str, target: UserId) -> TestResponse {
    let uri = format!("/v1/users/{target}");
    match write {
        "rename" => {
            fx.key("PATCH", &uri, Some(json!({ "display_name": "X" })))
                .await
        }
        "role-member" => {
            fx.key("PATCH", &uri, Some(json!({ "org_role": "member" })))
                .await
        }
        "memberships" => {
            fx.key("PUT", &format!("{uri}/memberships"), Some(json!([])))
                .await
        }
        "deactivate" => fx.key("POST", &format!("{uri}/deactivate"), None).await,
        _ => fx.key("POST", &format!("{uri}/reactivate"), None).await,
    }
}

fn bearer(key: &str) -> String {
    format!("Bearer {key}")
}

async fn key_request(
    app: &AuthApp,
    key: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> TestResponse {
    key_request_on(&app.router, key, method, uri, body).await
}

async fn key_request_on(
    router: &axum::Router,
    key: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> TestResponse {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", bearer(key));
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    common::send(router, common::from_peer(request, common::PEER)).await
}

async fn create_key(app: &AuthApp, token: &str, grant: Value) -> (String, String) {
    let created = common::call(
        &app.router,
        "POST",
        "/v1/api-keys",
        token,
        Some(json!({
            "name": format!("Key {}", uuid::Uuid::new_v4().simple()),
            "grant": grant,
        })),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let body = created.json();
    (
        body["api_key"]["id"].as_str().unwrap().to_owned(),
        body["key"].as_str().unwrap().to_owned(),
    )
}

fn invitation_body(email: &str, role: &str) -> Value {
    json!({ "email": email, "org_role": role, "memberships": [] })
}

/// One subscriber for the whole binary: a scoped one would miss events whose call sites another
/// test's thread registered first. Each test reads the lines of its own organization.
fn logs() -> &'static CapturedLogs {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    static LOGS: std::sync::OnceLock<CapturedLogs> = std::sync::OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = CapturedLogs::default();
        let format = tracing_subscriber::fmt::layer()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_filter(tracing_subscriber::filter::LevelFilter::INFO);
        let counter = StatementCounter.with_filter(
            tracing_subscriber::filter::Targets::new()
                .with_target("sqlx::query", tracing::Level::DEBUG),
        );
        let subscriber = tracing_subscriber::registry().with(format).with(counter);
        tracing::subscriber::set_global_default(subscriber).expect("one global subscriber");
        logs
    })
}

thread_local! {
    /// The statements this test's thread has run (a test runs on one thread).
    static STATEMENTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts every statement the pool runs on the test's thread (item 14 (n)).
struct StatementCounter;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for StatementCounter {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            STATEMENTS.with(|count| count.set(count.get() + 1));
        }
    }
}

fn statements() -> u64 {
    STATEMENTS.with(std::cell::Cell::get)
}

/// The log lines of one security event of `fx`'s organization.
fn event_lines(fx: &Fx, event: &str) -> Vec<String> {
    let organization = format!("organization_id={}", fx.org.id);
    logs()
        .contents()
        .lines()
        .filter(|line| line.contains(&format!("event=\"{event}\"")) && line.contains(&organization))
        .map(str::to_owned)
        .collect()
}

/// Every `team.user.*` security event line of `fx`'s organization.
fn user_events(fx: &Fx) -> Vec<String> {
    let organization = format!("organization_id={}", fx.org.id);
    logs()
        .contents()
        .lines()
        .filter(|line| line.contains("event=\"team.user.") && line.contains(&organization))
        .map(str::to_owned)
        .collect()
}

fn has_field(line: &str, field: &str) -> bool {
    line.split_whitespace()
        .any(|part| part.starts_with(&format!("{field}=")))
}

// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn an_admin_key_manages_members_and_names_itself_in_every_event() {
    let fx = Fx::new("keys-members").await;
    let address = fx.address("new");

    // A `member` invitation with a business unit role: the key's creator is the audit
    // metadata `invited_by`, and the email names the organization, never a person.
    let created = fx
        .key(
            "POST",
            "/v1/invitations",
            Some(json!({
                "email": address,
                "org_role": "member",
                "memberships": [{ "business_unit_id": fx.org.unit, "role": "recruiter" }],
            })),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let invitation = created.json();
    assert_eq!(invitation["invited_by"], fx.org.owner.to_string());
    let first = fx.mail.received().pop().unwrap();
    assert_eq!(
        first.subject,
        format!("You are invited to join {} Inc. on Veytor", fx.slug)
    );
    for name in ["Test User", "owner@example.com", "Key "] {
        assert!(!first.text.contains(name), "{}", first.text);
    }

    // Resend: the previous link stops working, `invited_by` is unchanged.
    let id = invitation["id"].as_str().unwrap();
    let resent = fx
        .key("POST", &format!("/v1/invitations/{id}/resend"), None)
        .await;
    assert_eq!(resent.status, 200, "{}", resent.text);
    assert_eq!(resent.json()["invited_by"], fx.org.owner.to_string());
    let second = fx.mail.received().pop().unwrap();
    assert_ne!(first.idempotency_key, second.idempotency_key);
    fx.is_dead(&first.token()).await;
    assert!(fx.accepts(&second.token()).await);
    let revoked = fx
        .key("DELETE", &format!("/v1/invitations/{id}"), None)
        .await;
    assert_eq!(revoked.status, 204, "{}", revoked.text);
    fx.is_dead(&second.token()).await;
    assert_eq!(fx.key("GET", "/v1/invitations", None).await.status, 200);

    // Member users: rename, replace memberships, deactivate, reactivate.
    let member = fx.member("member").await;
    let uri = format!("/v1/users/{member}");
    let renamed = fx
        .key("PATCH", &uri, Some(json!({ "display_name": "Renamed" })))
        .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
    assert_eq!(renamed.json()["display_name"], "Renamed");
    let replaced = fx
        .key(
            "PUT",
            &format!("{uri}/memberships"),
            Some(json!([{ "business_unit_id": fx.org.unit, "role": "interviewer" }])),
        )
        .await;
    assert_eq!(replaced.status, 200, "{}", replaced.text);
    let listed = fx.key("GET", "/v1/users", None).await;
    let users = listed.json();
    let shown = users["users"]
        .as_array()
        .unwrap()
        .iter()
        .find(|user| user["id"] == member.to_string())
        .unwrap();
    assert_eq!(shown["memberships"][0]["role"], "interviewer");
    assert_eq!(
        fx.key("POST", &format!("{uri}/deactivate"), None)
            .await
            .status,
        200
    );
    assert_eq!(
        fx.key("POST", &format!("{uri}/reactivate"), None)
            .await
            .status,
        200
    );

    // Each of the seven events once, naming the key and no user (spec §4, §7.5).
    for event in [
        "team.invitation.sent",
        "team.invitation.resent",
        "team.invitation.revoked",
        "team.user.display_name_changed",
        "team.user.memberships_changed",
        "team.user.deactivated",
        "team.user.reactivated",
    ] {
        let lines = event_lines(&fx, event);
        assert_eq!(lines.len(), 1, "{event}: {lines:?}");
        assert!(has_field(&lines[0], "api_key_id"), "{}", lines[0]);
        assert!(!has_field(&lines[0], "user_id"), "{}", lines[0]);
    }
    assert!(event_lines(&fx, "team.user.role_changed").is_empty());
}

#[tokio::test]
async fn a_key_never_grants_organization_wide_power() {
    let fx = Fx::new("keys-p16").await;
    let admin_user = fx.admin.to_string();
    let owner = fx.org.owner.to_string();
    let member = fx.member("promotable").await;

    // Pending privileged invitations that user sessions issued.
    let pending_admin = fx.address("pending-admin");
    let pending_owner = fx.address("pending-owner");
    let issued = fx
        .session(
            &fx.org.owner_token,
            "POST",
            "/v1/invitations",
            Some(invitation_body(&pending_admin, "admin")),
        )
        .await;
    assert_eq!(issued.status, 201, "{}", issued.text);
    let admin_invitation = issued.json()["id"].as_str().unwrap().to_owned();
    let issued = fx
        .session(
            &fx.org.owner_token,
            "POST",
            "/v1/invitations",
            Some(invitation_body(&pending_owner, "owner")),
        )
        .await;
    let owner_invitation = issued.json()["id"].as_str().unwrap().to_owned();
    // A deactivated admin, for `reactivate`.
    let sleeping = testing::insert_user(
        &fx.app.pool,
        fx.org.id,
        &fx.address("sleeping-admin"),
        OrgRole::Admin,
        None,
    )
    .await;
    assert_eq!(
        fx.session(
            &fx.org.owner_token,
            "POST",
            &format!("/v1/users/{sleeping}/deactivate"),
            None
        )
        .await
        .status,
        200
    );
    let archived_unit = testing::create_business_unit(&fx.app.pool, fx.org.id, "Archived").await;
    testing::set_business_unit_state(&fx.app.pool, archived_unit, true, false).await;
    let before = fx.snapshot().await;
    let mails = fx.mail.received().len();

    let cases: Vec<(&str, String, Option<Value>)> = vec![
        (
            "POST",
            "/v1/invitations".into(),
            Some(invitation_body(&fx.address("a1"), "admin")),
        ),
        (
            "POST",
            "/v1/invitations".into(),
            Some(invitation_body(&fx.address("a2"), "owner")),
        ),
        // A `member` invitation replaces a pending one: exact, other case with spaces.
        (
            "POST",
            "/v1/invitations".into(),
            Some(invitation_body(&pending_admin, "member")),
        ),
        (
            "POST",
            "/v1/invitations".into(),
            Some(invitation_body(&pending_owner, "member")),
        ),
        // A list the guards refuse (an archived unit) never turns the P16 `403` into a `422`.
        (
            "POST",
            "/v1/invitations".into(),
            Some(json!({
                "email": pending_admin,
                "org_role": "member",
                "memberships": [{ "business_unit_id": archived_unit, "role": "recruiter" }],
            })),
        ),
        (
            "POST",
            "/v1/invitations".into(),
            Some(invitation_body(
                &format!("  {}  ", pending_admin.to_uppercase()),
                "member",
            )),
        ),
        (
            "POST",
            "/v1/invitations".into(),
            Some(invitation_body(
                &format!("  {}  ", pending_owner.to_uppercase()),
                "member",
            )),
        ),
        (
            "POST",
            format!("/v1/invitations/{admin_invitation}/resend"),
            None,
        ),
        (
            "POST",
            format!("/v1/invitations/{owner_invitation}/resend"),
            None,
        ),
        (
            "DELETE",
            format!("/v1/invitations/{admin_invitation}"),
            None,
        ),
        (
            "DELETE",
            format!("/v1/invitations/{owner_invitation}"),
            None,
        ),
        (
            "PATCH",
            format!("/v1/users/{member}"),
            Some(json!({ "org_role": "admin" })),
        ),
        (
            "PATCH",
            format!("/v1/users/{member}"),
            Some(json!({ "org_role": "owner" })),
        ),
        (
            "PATCH",
            format!("/v1/users/{admin_user}"),
            Some(json!({ "display_name": "Renamed" })),
        ),
        (
            "PATCH",
            format!("/v1/users/{admin_user}"),
            Some(json!({ "org_role": "member" })),
        ),
        (
            "PATCH",
            format!("/v1/users/{owner}"),
            Some(json!({ "display_name": "Renamed" })),
        ),
        (
            "PATCH",
            format!("/v1/users/{owner}"),
            Some(json!({ "org_role": "member" })),
        ),
        // A deactivated admin: every write is as forbidden as on an active one.
        (
            "PATCH",
            format!("/v1/users/{sleeping}"),
            Some(json!({ "display_name": "Renamed" })),
        ),
        (
            "PATCH",
            format!("/v1/users/{sleeping}"),
            Some(json!({ "org_role": "member" })),
        ),
        (
            "PUT",
            format!("/v1/users/{sleeping}/memberships"),
            Some(json!([])),
        ),
        ("POST", format!("/v1/users/{sleeping}/deactivate"), None),
        (
            "PUT",
            format!("/v1/users/{admin_user}/memberships"),
            Some(json!([])),
        ),
        (
            "PUT",
            format!("/v1/users/{owner}/memberships"),
            Some(json!([])),
        ),
        ("POST", format!("/v1/users/{admin_user}/deactivate"), None),
        ("POST", format!("/v1/users/{owner}/deactivate"), None),
        ("POST", format!("/v1/users/{sleeping}/reactivate"), None),
        ("POST", format!("/v1/users/{owner}/reactivate"), None),
    ];
    for (method, uri, body) in cases {
        let response = fx.key(method, &uri, body.clone()).await;
        assert_problem(&response, 403, "forbidden");
        assert_eq!(fx.snapshot().await, before, "{method} {uri} {body:?}");
        assert_eq!(fx.mail.received().len(), mails, "{method} {uri}");
    }

    // The privileged invitations are still pending, with their links valid.
    assert_eq!(fx.pending_for(&pending_admin).await.len(), 1);
    assert_eq!(fx.pending_for(&pending_owner).await.len(), 1);

    // An expired pending privileged invitation still blocks a key's `member` invitation.
    fx.app
        .clock
        .set(common::start_time() + Duration::from_secs(8 * 24 * 3600));
    let expired = fx
        .key(
            "POST",
            "/v1/invitations",
            Some(invitation_body(&pending_admin, "member")),
        )
        .await;
    assert_problem(&expired, 403, "forbidden");
    for variant in [
        pending_owner.clone(),
        format!("  {}  ", pending_owner.to_uppercase()),
        format!("  {}  ", pending_admin.to_uppercase()),
    ] {
        let expired = fx
            .key(
                "POST",
                "/v1/invitations",
                Some(invitation_body(&variant, "member")),
            )
            .await;
        assert_problem(&expired, 403, "forbidden");
    }
    assert_eq!(fx.mail.received().len(), mails, "no email for any of them");
    fx.app.clock.set(common::start_time());

    // A pending privileged invitation of another organization changes nothing.
    let other = team::org(&fx.app, "keys-p16-other").await;
    let shared = fx.address("shared");
    let foreign = fx
        .session(
            &other.owner_token,
            "POST",
            "/v1/invitations",
            Some(invitation_body(&shared, "admin")),
        )
        .await;
    assert_eq!(foreign.status, 201, "{}", foreign.text);
    let control = fx
        .key(
            "POST",
            "/v1/invitations",
            Some(invitation_body(&shared, "member")),
        )
        .await;
    assert_eq!(control.status, 201, "{}", control.text);
    let other_pending = fx
        .session(&other.owner_token, "GET", "/v1/invitations", None)
        .await;
    assert_eq!(other_pending.json()["invitations"][0]["org_role"], "admin");
    assert_eq!(
        other_pending.json()["invitations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // The takeover path end to end: no user other than the owners and admins holds
    // `api_keys.manage`, and revoking the key leaves a pending `member` invitation of the key.
    let admins = fx
        .rows("SELECT id::text FROM users WHERE organization_id = $1 AND org_role <> 'member'")
        .await;
    // The owner, the admin, and the deactivated admin: none came from the key.
    assert_eq!(admins.len(), 3, "{admins:?}");
    let revoked = fx
        .session(
            &fx.org.owner_token,
            "DELETE",
            &format!("/v1/api-keys/{}", fx.key_id),
            None,
        )
        .await;
    assert_eq!(revoked.status, 204);
    assert_eq!(fx.pending_for(&shared).await.len(), 1);
    let token = fx.mail.received().pop().unwrap().token();
    let accepted = team::accept(&fx.app, &token, "New Person", "a long password here").await;
    assert_eq!(accepted.status, 200, "{}", accepted.text);
    assert_eq!(accepted.json()["user"]["org_role"], "member");
}

#[tokio::test]
async fn a_second_owner_demotes_the_creator_and_the_key_then_renames_them() {
    let fx = Fx::new("keys-creator").await;
    let second = testing::insert_user(
        &fx.app.pool,
        fx.org.id,
        &fx.address("owner2"),
        OrgRole::Owner,
        None,
    )
    .await;
    let second_token = common::session_for(&fx.app.pool, fx.org.id, second).await;
    let creator = fx.org.owner;
    // While the creator is an owner, the key may not touch them.
    let refused = fx
        .key(
            "PATCH",
            &format!("/v1/users/{creator}"),
            Some(json!({ "display_name": "Renamed" })),
        )
        .await;
    assert_problem(&refused, 403, "forbidden");
    let demoted = fx
        .session(
            &second_token,
            "PATCH",
            &format!("/v1/users/{creator}"),
            Some(json!({ "org_role": "member" })),
        )
        .await;
    assert_eq!(demoted.status, 200, "{}", demoted.text);
    // The key outlives its creator's power and treats the creator as any `member`.
    let renamed = fx
        .key(
            "PATCH",
            &format!("/v1/users/{creator}"),
            Some(json!({ "display_name": "Renamed" })),
        )
        .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
    assert_eq!(renamed.json()["display_name"], "Renamed");
}

// ---------------------------------------------------------------------------------------------
// No email under the organization lock, and a failed send changes nothing (item 14 (a), (b)).

#[tokio::test]
async fn a_failed_send_changes_nothing_and_the_previous_link_keeps_working() {
    let fx = Fx::new("keys-failed-send").await;
    for via in BOTH {
        let address = fx.address(&format!("failed-{via:?}").to_lowercase());

        // A creation whose send is held and then fails: nothing is stored meanwhile, and the
        // link in the held email never works.
        let mut held = fx.mail.hold_next();
        let (response, ()) = tokio::join!(
            fx.via(
                via,
                "POST",
                "/v1/invitations",
                Some(invitation_body(&address, "member"))
            ),
            async {
                held.held().await;
                assert!(fx.pending_for(&address).await.is_empty());
                fx.is_dead(&fx.last_token()).await;
                held.fail();
            }
        );
        assert_problem(&response, 502, "upstream-failed");
        assert!(fx.pending_for(&address).await.is_empty());
        fx.is_dead(&fx.last_token()).await;

        let created = fx
            .via(
                via,
                "POST",
                "/v1/invitations",
                Some(invitation_body(&address, "member")),
            )
            .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let id = created.json()["id"].as_str().unwrap().to_owned();
        let first = fx.last_token();
        let before = fx.invitations_state().await;

        // A replacement and a resend that fail leave the invitation as it was.
        fx.mail.fail_all(true);
        let replaced = fx
            .via(
                via,
                "POST",
                "/v1/invitations",
                Some(invitation_body(&address, "member")),
            )
            .await;
        assert_problem(&replaced, 502, "upstream-failed");
        assert_eq!(fx.invitations_state().await, before);
        assert!(fx.accepts(&first).await);
        fx.is_dead(&fx.last_token()).await;
        let resent = fx
            .via(via, "POST", &format!("/v1/invitations/{id}/resend"), None)
            .await;
        assert_problem(&resent, 502, "upstream-failed");
        assert_eq!(fx.invitations_state().await, before);
        assert!(fx.accepts(&first).await);
        fx.is_dead(&fx.last_token()).await;
        fx.mail.fail_all(false);

        // A held resend that fails: the previous link works while it is held.
        let resend_uri = format!("/v1/invitations/{id}/resend");
        let mut held = fx.mail.hold_next();
        let (response, ()) = tokio::join!(fx.via(via, "POST", &resend_uri, None), async {
            held.held().await;
            assert!(fx.accepts(&first).await);
            fx.is_dead(&fx.last_token()).await;
            held.fail();
        });
        assert_problem(&response, 502, "upstream-failed");
        assert_eq!(fx.invitations_state().await, before);
    }
    // No success event for any failed send: only the two creations that worked.
    assert_eq!(event_lines(&fx, "team.invitation.sent").len(), 2);
    assert!(event_lines(&fx, "team.invitation.resent").is_empty());
}

#[tokio::test]
async fn no_email_is_sent_under_the_organization_lock() {
    let fx = Fx::new("keys-no-lock-send").await;
    let member = fx.member("member").await;
    for via in BOTH {
        for resend in [false, true] {
            let held_address = fx.address(&format!("held-{via:?}-{resend}").to_lowercase());
            let held_uri = if resend {
                // An invitation to resend; its creation email is delivered at once.
                let created = fx
                    .via(
                        via,
                        "POST",
                        "/v1/invitations",
                        Some(invitation_body(&held_address, "member")),
                    )
                    .await;
                assert_eq!(created.status, 201, "{}", created.text);
                format!(
                    "/v1/invitations/{}/resend",
                    created.json()["id"].as_str().unwrap()
                )
            } else {
                "/v1/invitations".to_owned()
            };
            let held_body = (!resend).then(|| invitation_body(&held_address, "member"));
            let mut held = fx.mail.hold_next();
            let (held_response, ()) =
                tokio::join!(fx.via(via, "POST", &held_uri, held_body), async {
                    held.held().await;
                    // Each of these completes while the first email is held.
                    let renamed = fx
                        .session(
                            &fx.org.owner_token,
                            "PATCH",
                            &format!("/v1/users/{member}"),
                            Some(json!({ "display_name": format!("Name {via:?} {resend}") })),
                        )
                        .await;
                    assert_eq!(renamed.status, 200, "{}", renamed.text);
                    let other = fx.address(&format!("other-{via:?}-{resend}").to_lowercase());
                    let sibling = fx
                        .via(
                            via,
                            "POST",
                            "/v1/invitations",
                            Some(invitation_body(&other, "member")),
                        )
                        .await;
                    assert_eq!(sibling.status, 201, "{}", sibling.text);
                    let reset = common::team::public_post(
                        &fx.app,
                        "/v1/auth/password-reset",
                        json!({ "organization_slug": fx.slug, "email": fx.address("member") }),
                    )
                    .await;
                    assert_eq!(reset.status, 202, "{}", reset.text);
                    fx.app.background.idle().await;
                    assert!(
                        fx.mail
                            .received()
                            .iter()
                            .any(|mail| mail.subject == "Reset your Veytor password"),
                        "the reset email reaches the double while the invitation email is held"
                    );
                    held.deliver();
                });
            assert!(
                held_response.status == 201 || held_response.status == 200,
                "{}",
                held_response.text
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Overlapping requests: at most one commits (item 14 (c), (e)), also under repeatable read.

async fn overlap_fixture(slug: &str, repeatable_read: bool) -> Fx {
    let mail = HoldingSender::new();
    let email = mail.clone() as Arc<dyn EmailSender>;
    let app = if repeatable_read {
        AuthApp::with_repeatable_read(Some(email)).await
    } else {
        AuthApp::with_email(email).await
    };
    Fx::on(app, mail, slug).await
}

#[tokio::test]
async fn overlapping_requests_for_one_address_let_one_commit() {
    for (slug, repeatable_read) in [("keys-overlap", false), ("keys-overlap-rr", true)] {
        let fx = overlap_fixture(slug, repeatable_read).await;

        // (c) A key's creation observed no row; an admin session invites the same address as
        // `admin` meanwhile: the key's request answers `409`, the admin invitation is untouched.
        let address = fx.address("contested");
        let mut held = fx.mail.hold_next();
        let (key_response, admin_state) = tokio::join!(
            fx.key(
                "POST",
                "/v1/invitations",
                Some(invitation_body(&address, "member"))
            ),
            async {
                held.held().await;
                let admin = fx
                    .session(
                        &fx.admin_token,
                        "POST",
                        "/v1/invitations",
                        Some(invitation_body(&address, "admin")),
                    )
                    .await;
                assert_eq!(admin.status, 201, "{}", admin.text);
                let state = fx.invitations_state().await;
                held.deliver();
                state
            }
        );
        assert_problem(&key_response, 409, "conflict");
        assert_eq!(fx.invitations_state().await, admin_state);
        let mails = fx.mail.received();
        assert_eq!(mails.len(), 2);
        assert!(fx.accepts(&mails[1].token()).await);
        fx.is_dead(&mails[0].token()).await;

        // (e) Create A is held; create B for the same address commits; A answers `409`.
        let address = fx.address("racing");
        let mut held = fx.mail.hold_next();
        let (a, ()) = tokio::join!(
            fx.key(
                "POST",
                "/v1/invitations",
                Some(invitation_body(&address, "member"))
            ),
            async {
                held.held().await;
                let b = fx
                    .session(
                        &fx.admin_token,
                        "POST",
                        "/v1/invitations",
                        Some(invitation_body(&address, "member")),
                    )
                    .await;
                assert_eq!(b.status, 201, "{}", b.text);
                held.deliver();
            }
        );
        assert_problem(&a, 409, "conflict");
        let pending = fx.pending_for(&address).await;
        assert_eq!(pending.len(), 1);
        let mails = fx.mail.received();
        let (a_mail, b_mail) = (&mails[mails.len() - 2], &mails[mails.len() - 1]);
        assert!(fx.accepts(&b_mail.token()).await);
        fx.is_dead(&a_mail.token()).await;
        assert_ne!(a_mail.idempotency_key, b_mail.idempotency_key);

        // A replacement held while another replacement commits.
        let before = fx.invitations_state().await.len();
        let mut held = fx.mail.hold_next();
        let (a, ()) = tokio::join!(
            fx.key(
                "POST",
                "/v1/invitations",
                Some(invitation_body(&address, "member"))
            ),
            async {
                held.held().await;
                let b = fx
                    .session(
                        &fx.admin_token,
                        "POST",
                        "/v1/invitations",
                        Some(invitation_body(&address, "member")),
                    )
                    .await;
                assert_eq!(b.status, 201, "{}", b.text);
                held.deliver();
            }
        );
        assert_problem(&a, 409, "conflict");
        assert_eq!(fx.invitations_state().await.len(), before + 1);
        assert_eq!(fx.pending_for(&address).await.len(), 1);

        // Create, commit, and revoke: A observed no row; B commits and is revoked; A answers
        // `409` and no invitation is pending.
        let address = fx.address("revoked-meanwhile");
        let mut held = fx.mail.hold_next();
        let (a, ()) = tokio::join!(
            fx.key(
                "POST",
                "/v1/invitations",
                Some(invitation_body(&address, "member"))
            ),
            async {
                held.held().await;
                let b = fx
                    .session(
                        &fx.admin_token,
                        "POST",
                        "/v1/invitations",
                        Some(invitation_body(&address, "member")),
                    )
                    .await;
                assert_eq!(b.status, 201, "{}", b.text);
                let revoked = fx
                    .session(
                        &fx.admin_token,
                        "DELETE",
                        &format!("/v1/invitations/{}", b.json()["id"].as_str().unwrap()),
                        None,
                    )
                    .await;
                assert_eq!(revoked.status, 204);
                held.deliver();
            }
        );
        assert_problem(&a, 409, "conflict");
        assert!(fx.pending_for(&address).await.is_empty());
    }
}

#[tokio::test]
async fn overlapping_resends_with_the_clock_held_deliver_different_keys() {
    let fx = Fx::new("keys-resends").await;
    let address = fx.address("twice");
    let created = fx
        .key(
            "POST",
            "/v1/invitations",
            Some(invitation_body(&address, "member")),
        )
        .await;
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let uri = format!("/v1/invitations/{id}/resend");
    let mut held = fx.mail.hold_next();
    let (first, ()) = tokio::join!(fx.key("POST", &uri, None), async {
        held.held().await;
        let second = fx.session(&fx.admin_token, "POST", &uri, None).await;
        assert_eq!(second.status, 200, "{}", second.text);
        held.deliver();
    });
    assert_problem(&first, 409, "conflict");
    let mails = fx.mail.received();
    assert_eq!(mails.len(), 3);
    assert_ne!(mails[1].idempotency_key, mails[2].idempotency_key);
    assert!(fx.accepts(&mails[2].token()).await);
    fx.is_dead(&mails[1].token()).await;
    fx.is_dead(&mails[0].token()).await;
}

#[tokio::test]
async fn each_issuance_has_its_own_key_with_the_clock_held() {
    let fx = Fx::new("keys-held-clock").await;
    for via in BOTH {
        let address = fx.address(&format!("held-{via:?}").to_lowercase());
        let created = fx
            .via(
                via,
                "POST",
                "/v1/invitations",
                Some(invitation_body(&address, "member")),
            )
            .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let id = created.json()["id"].as_str().unwrap().to_owned();
        for _ in 0..2 {
            let resent = fx
                .via(via, "POST", &format!("/v1/invitations/{id}/resend"), None)
                .await;
            assert_eq!(resent.status, 200, "{}", resent.text);
        }
        let mails: Vec<_> = fx
            .mail
            .received()
            .into_iter()
            .filter(|mail| mail.to == address)
            .collect();
        assert_eq!(mails.len(), 3);
        let keys: std::collections::BTreeSet<_> = mails
            .iter()
            .map(|mail| mail.idempotency_key.clone())
            .collect();
        assert_eq!(keys.len(), 3, "{keys:?}");
        for key in &keys {
            assert!(key.starts_with(&format!("invitation.{id}.")), "{key}");
            for token in mails.iter().map(|mail| mail.token()) {
                assert!(!key.contains(&token));
            }
            assert!(!key.contains(&address));
        }
        assert!(fx.accepts(&mails[2].token()).await);
        fx.is_dead(&mails[0].token()).await;
        fx.is_dead(&mails[1].token()).await;
    }
    // Two reset links of one user, with the clock held: two emails, two keys.
    fx.member("resetting").await;
    for _ in 0..2 {
        let reset = common::team::public_post(
            &fx.app,
            "/v1/auth/password-reset",
            json!({ "organization_slug": fx.slug, "email": fx.address("resetting") }),
        )
        .await;
        assert_eq!(reset.status, 202, "{}", reset.text);
        fx.app.background.idle().await;
    }
    let resets: Vec<_> = fx
        .mail
        .received()
        .into_iter()
        .filter(|mail| mail.subject == "Reset your Veytor password")
        .collect();
    assert_eq!(resets.len(), 2);
    assert_ne!(resets[0].idempotency_key, resets[1].idempotency_key);
}

// ---------------------------------------------------------------------------------------------
// The caller is re-read under the lock (items 6 (d), 14 (f), (j), item 11).

#[tokio::test]
async fn a_credential_lost_during_the_send_refuses_the_write_and_records_no_use() {
    for loss in ["revoke-key", "demote", "deactivate", "sign-out"] {
        for kind in ["member", "admin"] {
            if loss == "revoke-key" && kind == "admin" {
                continue;
            }
            let fx = Fx::new(&format!("keys-loss-{loss}-{kind}")).await;
            let via = if loss == "revoke-key" {
                Via::Key
            } else {
                Via::Admin
            };
            if loss == "revoke-key" {
                log_updates(&fx, "api_keys").await;
            }
            let address = fx.address("lost");
            let mut held = fx.mail.hold_next();
            let expected = if loss == "demote" { 403 } else { 401 };
            let (response, ()) = tokio::join!(
                fx.via(
                    via,
                    "POST",
                    "/v1/invitations",
                    Some(invitation_body(&address, kind))
                ),
                async {
                    held.held().await;
                    let lost = match loss {
                        "revoke-key" => {
                            fx.session(
                                &fx.org.owner_token,
                                "DELETE",
                                &format!("/v1/api-keys/{}", fx.key_id),
                                None,
                            )
                            .await
                        }
                        "demote" => {
                            fx.session(
                                &fx.org.owner_token,
                                "PATCH",
                                &format!("/v1/users/{}", fx.admin),
                                Some(json!({ "org_role": "member" })),
                            )
                            .await
                        }
                        "deactivate" => {
                            fx.session(
                                &fx.org.owner_token,
                                "POST",
                                &format!("/v1/users/{}/deactivate", fx.admin),
                                None,
                            )
                            .await
                        }
                        _ => {
                            fx.session(&fx.admin_token, "DELETE", "/v1/auth/sessions/current", None)
                                .await
                        }
                    };
                    assert!(lost.status == 200 || lost.status == 204, "{}", lost.text);
                    held.deliver();
                }
            );
            let slug = if expected == 401 {
                "unauthenticated"
            } else {
                "forbidden"
            };
            assert_problem(&response, expected, slug);
            assert!(fx.pending_for(&address).await.is_empty());
            // The email was delivered, and its link never works.
            assert_eq!(fx.mail.received().len(), 1);
            fx.is_dead(&fx.last_token()).await;
            assert!(event_lines(&fx, "team.invitation.sent").is_empty());
            if loss == "revoke-key" {
                // A key revoked in flight is never recorded as used: the only write to its row
                // is the revocation.
                assert_eq!(fx.last_used().await, None);
                assert_eq!(updates_of(&fx, "api_keys", &fx.key_id).await, 1);
            }
        }
    }

    // Control: the same request with the key still valid succeeds and records the use once.
    let fx = Fx::new("keys-loss-control").await;
    assert_eq!(fx.last_used().await, None);
    log_updates(&fx, "api_keys").await;
    let created = fx
        .key(
            "POST",
            "/v1/invitations",
            Some(invitation_body(&fx.address("ok"), "member")),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    assert!(fx.last_used().await.is_some());
    assert_eq!(
        updates_of(&fx, "api_keys", &fx.key_id).await,
        1,
        "the use is written exactly once"
    );
}

#[tokio::test]
async fn a_user_write_waiting_for_the_lock_decides_on_the_committed_state() {
    use ats_core::auth::sessions;
    let fx = Fx::new("keys-locked-writes").await;
    let now = common::start_time();

    // (a) A promotion in flight, and (b) a promotion committed first: every key write on the
    // promoted user is forbidden, and the user's role, name, status, memberships, and sessions
    // are as the promotion left them.
    for first in [false, true] {
        for write in [
            "rename",
            "role-member",
            "memberships",
            "deactivate",
            "reactivate",
        ] {
            let target = fx.member(&format!("promoted-{first}-{write}")).await;
            let session = testing::insert_session(&fx.app.pool, fx.org.id, target, now).await;
            drop(session);
            if write == "reactivate" {
                let off = fx
                    .session(
                        &fx.org.owner_token,
                        "POST",
                        &format!("/v1/users/{target}/deactivate"),
                        None,
                    )
                    .await;
                assert_eq!(off.status, 200);
            }
            if first {
                let mut tx = testing::tenant_tx(&fx.app.pool, fx.org.id).await;
                repo::organizations::lock(&mut tx).await.unwrap();
                repo::users::update(&mut tx, target, "Promoted", OrgRole::Admin)
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
                let promoted = target_state(&fx, target).await;
                let response = user_write(&fx, write, target).await;
                assert_problem(&response, 403, "forbidden");
                assert_eq!(
                    target_state(&fx, target).await,
                    promoted,
                    "{write}: promotion first"
                );
            } else {
                let before = target_state(&fx, target).await;
                let (mut tx, pid) = fx.hold_organization().await;
                let (response, ()) = tokio::join!(user_write(&fx, write, target), async {
                    testing::until_someone_waits_on(&fx.app.pool, pid).await;
                    repo::users::update(&mut tx, target, "Promoted", OrgRole::Admin)
                        .await
                        .unwrap();
                    tx.commit().await.unwrap();
                });
                assert_problem(&response, 403, "forbidden");
                let after = target_state(&fx, target).await;
                let user_row = after.iter().find(|row| row.starts_with("user|")).unwrap();
                let expected = if write == "reactivate" {
                    "user|admin|Promoted|deactivated"
                } else {
                    "user|admin|Promoted|active"
                };
                assert_eq!(user_row, expected, "{write}: promotion in flight");
                // Only the user row changed: the memberships and sessions are as they were.
                let kept = |rows: &[String]| {
                    rows.iter()
                        .filter(|row| !row.starts_with("user|"))
                        .cloned()
                        .collect::<Vec<_>>()
                };
                assert_eq!(kept(&after), kept(&before), "{write}");
                assert!(
                    after.iter().any(|row| row.starts_with("membership|")),
                    "{write}: the membership is still there"
                );
            }
        }
    }

    // (c) A privileged invitation in flight for the address of a key's `member` invitation.
    for role in ["owner", "admin"] {
        let address = fx.address(&format!("privileged-{role}"));
        let (mut tx, pid) = fx.hold_organization().await;
        let before = fx.mail.received().len();
        let key_request = fx.key(
            "POST",
            "/v1/invitations",
            Some(invitation_body(&address, "member")),
        );
        let (response, ()) = tokio::join!(key_request, async {
            testing::until_someone_waits_on(&fx.app.pool, pid).await;
            let owner = ats_core::ids::InvitationId::new();
            let token = ats_core::auth::link_token::LinkToken::generate();
            repo::invitations::insert(
                &mut tx,
                &repo::invitations::NewInvitation {
                    id: owner,
                    email: &address,
                    org_role: if role == "owner" {
                        OrgRole::Owner
                    } else {
                        OrgRole::Admin
                    },
                    memberships: &std::collections::BTreeMap::new(),
                    invited_by: fx.org.owner,
                    token_hash: token.hash(),
                    now,
                    expires_at: ats_core::auth::invitations::expiry(now),
                },
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        });
        assert_problem(&response, 403, "forbidden");
        assert_eq!(
            fx.mail.received().len(),
            before,
            "no email for the key's request"
        );
        let pending = fx.pending_for(&address).await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["org_role"], role);
    }

    // (d) The caller's credential lost while the write waits: a revoked key and an ended
    // session both get `401`, and nothing changes.
    let target = fx.member("lost-credential").await;
    let mut deactivated = false;
    let writes: [(&str, String, Option<Value>); 4] = {
        let uri = format!("/v1/users/{target}");
        [
            ("PATCH", uri.clone(), Some(json!({ "display_name": "X" }))),
            ("PUT", format!("{uri}/memberships"), Some(json!([]))),
            ("POST", format!("{uri}/deactivate"), None),
            ("POST", format!("{uri}/reactivate"), None),
        ]
    };
    for (method, uri, body) in writes {
        // `reactivate` runs on a deactivated `member`, as the spec's case (d) names it.
        if uri.ends_with("/reactivate") && !deactivated {
            let ended = fx
                .session(
                    &fx.org.owner_token,
                    "POST",
                    &format!("/v1/users/{target}/deactivate"),
                    None,
                )
                .await;
            assert_eq!(ended.status, 200, "{}", ended.text);
            deactivated = true;
        }
        for credential in ["key", "session"] {
            let user = testing::insert_user(
                &fx.app.pool,
                fx.org.id,
                &fx.address(&format!("c-{credential}-{}", uuid::Uuid::new_v4().simple())),
                OrgRole::Admin,
                None,
            )
            .await;
            let token = testing::insert_session(&fx.app.pool, fx.org.id, user, now).await;
            let principal = sessions::resolve(&fx.app.pool, &token, now)
                .await
                .unwrap()
                .unwrap()
                .0;
            let (key_id, key) =
                create_key(&fx.app, &fx.org.owner_token, json!({ "role": "admin" })).await;
            let before = fx.snapshot().await;
            let events_before = user_events(&fx);
            let (mut tx, pid) = fx.hold_organization().await;
            let request = async {
                if credential == "key" {
                    key_request(&fx.app, &key, method, &uri, body.clone()).await
                } else {
                    fx.session(token.cookie_value(), method, &uri, body.clone())
                        .await
                }
            };
            let (response, ()) = tokio::join!(request, async {
                testing::until_someone_waits_on(&fx.app.pool, pid).await;
                if credential == "key" {
                    repo::api_keys::revoke(
                        &mut tx,
                        ats_core::ids::ApiKeyId::from_uuid(uuid::Uuid::parse_str(&key_id).unwrap()),
                        now,
                    )
                    .await
                    .unwrap();
                } else {
                    repo::sessions::revoke(&mut tx, principal.session_id(), now)
                        .await
                        .unwrap();
                }
                tx.commit().await.unwrap();
            });
            assert_problem(&response, 401, "unauthenticated");
            assert_eq!(user_events(&fx), events_before, "no team.user.* event");
            // The only change is the revoked credential itself.
            let after = fx.snapshot().await;
            if credential == "key" {
                assert_eq!(after, before, "{method} {uri}");
            } else {
                let strip =
                    |snapshot: &str| snapshot.lines().take(3).collect::<Vec<_>>().join("\n");
                assert_eq!(strip(&after), strip(&before), "{method} {uri}");
            }
            if uri.ends_with("/reactivate") {
                let status = fx
                    .rows(&format!(
                        "SELECT status::text FROM users WHERE organization_id = $1 AND id = '{target}'"
                    ))
                    .await;
                assert_eq!(status, vec!["deactivated".to_owned()], "still deactivated");
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Bounded waits (item 14 (l), (m), (n), (u)).

#[tokio::test]
async fn a_caller_without_the_permission_never_waits_and_authorized_writes_time_out() {
    let fx = Fx::new("keys-waits").await;
    let recruiter = fx.member("recruiter").await;
    let recruiter_token = common::session_for(&fx.app.pool, fx.org.id, recruiter).await;
    let (_, unit_key) = create_key(
        &fx.app,
        &fx.org.owner_token,
        json!({ "role": "recruiter", "business_unit_id": fx.org.unit }),
    )
    .await;
    let address = fx.address("pending");
    let created = fx
        .key(
            "POST",
            "/v1/invitations",
            Some(invitation_body(&address, "member")),
        )
        .await;
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let mails = fx.mail.received().len();

    let (tx, _) = fx.hold_organization().await;
    for (method, uri, body) in [
        (
            "POST",
            "/v1/invitations".to_owned(),
            Some(invitation_body(&fx.address("x"), "member")),
        ),
        ("POST", format!("/v1/invitations/{id}/resend"), None),
        ("DELETE", format!("/v1/invitations/{id}"), None),
    ] {
        let denied = quickly(fx.session(&recruiter_token, method, &uri, body.clone())).await;
        assert_problem(&denied, 403, "forbidden");
        let denied = quickly(key_request(&fx.app, &unit_key, method, &uri, body)).await;
        assert_problem(&denied, 403, "forbidden");
    }
    let member = fx.member("denied-user").await;
    for (method, uri, body) in [
        (
            "PATCH",
            format!("/v1/users/{member}"),
            Some(json!({ "display_name": "X" })),
        ),
        (
            "PUT",
            format!("/v1/users/{member}/memberships"),
            Some(json!([])),
        ),
        ("POST", format!("/v1/users/{member}/deactivate"), None),
        ("POST", format!("/v1/users/{member}/reactivate"), None),
    ] {
        let denied = quickly(fx.session(&recruiter_token, method, &uri, body)).await;
        assert_problem(&denied, 403, "forbidden");
    }
    tx.commit().await.unwrap();
    assert_eq!(fx.mail.received().len(), mails);
}

#[tokio::test]
async fn lock_waits_are_bounded_in_both_phases_of_an_issuance() {
    let fx = Fx::new("keys-timeouts").await;
    for via in BOTH {
        for operation in ["create", "replace", "resend", "revoke"] {
            let address = fx.address(&format!("t-{via:?}-{operation}").to_lowercase());
            let (method, uri, body, previous) = match operation {
                "create" => (
                    "POST",
                    "/v1/invitations".to_owned(),
                    Some(invitation_body(&address, "member")),
                    None,
                ),
                _ => {
                    let created = fx
                        .session(
                            &fx.admin_token,
                            "POST",
                            "/v1/invitations",
                            Some(invitation_body(&address, "member")),
                        )
                        .await;
                    assert_eq!(created.status, 201, "{}", created.text);
                    let id = created.json()["id"].as_str().unwrap().to_owned();
                    let previous = fx.last_token();
                    match operation {
                        "replace" => (
                            "POST",
                            "/v1/invitations".to_owned(),
                            Some(invitation_body(&address, "member")),
                            Some(previous),
                        ),
                        "resend" => (
                            "POST",
                            format!("/v1/invitations/{id}/resend"),
                            None,
                            Some(previous),
                        ),
                        _ => (
                            "DELETE",
                            format!("/v1/invitations/{id}"),
                            None,
                            Some(previous),
                        ),
                    }
                }
            };

            // Before the send: the first transaction waits for the lock and times out.
            let state = fx.invitations_state().await;
            let mails = fx.mail.received().len();
            let (tx, pid) = fx.hold_organization().await;
            let (response, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(
                    fx.via(via, method, &uri, body.clone()),
                    testing::until_someone_waits_on(&fx.app.pool, pid),
                )
            })
            .await
            .expect("the wait is bounded by the lock timeout");
            tx.commit().await.unwrap();
            assert_eq!(response.status, 503, "{operation}: {}", response.text);
            assert_eq!(response.headers["retry-after"], "2");
            assert_eq!(fx.invitations_state().await, state);
            assert_eq!(
                fx.mail.received().len(),
                mails,
                "zero sends before the send"
            );
            if let Some(previous) = &previous {
                assert!(fx.accepts(previous).await);
            }
            if operation == "revoke" {
                continue;
            }

            // After the send: the email was delivered, the second transaction times out, the
            // mailed link never works, and the same request repeated succeeds.
            let mut held = fx.mail.hold_next();
            let request = fx.via(via, method, &uri, body.clone());
            tokio::pin!(request);
            tokio::select! {
                _ = &mut request => panic!("the send is held"),
                () = held.held() => {}
            }
            let (tx, pid) = fx.hold_organization().await;
            held.deliver();
            let (response, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(request, testing::until_someone_waits_on(&fx.app.pool, pid))
            })
            .await
            .expect("the second wait is bounded too");
            tx.commit().await.unwrap();
            assert_eq!(response.status, 503, "{operation}: {}", response.text);
            assert_eq!(response.headers["retry-after"], "2");
            assert_eq!(fx.mail.received().len(), mails + 1);
            assert_eq!(fx.invitations_state().await, state);
            fx.is_dead(&fx.last_token()).await;
            let again = fx.via(via, method, &uri, body.clone()).await;
            assert!(again.status == 200 || again.status == 201, "{}", again.text);
            assert_eq!(fx.mail.received().len(), mails + 2);
            assert!(fx.accepts(&fx.last_token()).await);
            if let Some(previous) = &previous {
                fx.is_dead(previous).await;
            }
        }
    }
}

#[tokio::test]
async fn an_acceptance_judges_expiry_after_the_organization_lock() {
    let fx = Fx::new("keys-accept-expiry").await;
    for waits_past_expiry in [true, false] {
        let address = fx.address(&format!("late-{waits_past_expiry}"));
        let created = fx
            .key(
                "POST",
                "/v1/invitations",
                Some(invitation_body(&address, "member")),
            )
            .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let token = fx.last_token();
        let expires_at: jiff::Timestamp = created.json()["expires_at"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let (tx, pid) = fx.hold_organization().await;
        let (response, ()) = tokio::join!(
            team::accept(&fx.app, &token, "Late Person", "a long password here"),
            async {
                testing::until_someone_waits_on(&fx.app.pool, pid).await;
                if waits_past_expiry {
                    fx.app.clock.set(expires_at + Duration::from_secs(1));
                }
                tx.commit().await.unwrap();
            }
        );
        fx.app.clock.set(common::start_time());
        if waits_past_expiry {
            assert_problem(&response, 400, "invalid-token");
            assert!(response.headers.get("set-cookie").is_none());
            let users = fx
                .rows(&format!(
                    "SELECT id::text FROM users WHERE organization_id = $1 AND email = '{address}'"
                ))
                .await;
            assert!(users.is_empty());
        } else {
            assert_eq!(response.status, 200, "{}", response.text);
        }
    }
}

#[tokio::test]
async fn membership_lists_are_checked_before_any_lock() {
    let fx = Fx::new("keys-lists").await;
    let member = fx.member("listed").await;
    let entry = |unit: ats_core::ids::BusinessUnitId| json!({ "business_unit_id": unit, "role": "recruiter" });
    // One entry above the cap, on distinct units, so only the size is wrong.
    let distinct = units(&fx, CAP + 1).await;
    assert_eq!(
        distinct
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        CAP + 1
    );
    let lists = [
        ("memberships.too_many", memberships_of(&distinct)),
        (
            "memberships.duplicate_unit",
            json!([entry(fx.org.unit), entry(fx.org.unit)]),
        ),
    ];
    let before = fx.snapshot().await;
    let (tx, _) = fx.hold_organization().await;
    for via in BOTH {
        for (code, list) in &lists {
            let create = quickly(fx.via(
                via,
                "POST",
                "/v1/invitations",
                Some(json!({ "email": fx.address("big"), "org_role": "member", "memberships": list })),
            ))
            .await;
            assert!(
                common::team::error_codes(&create).contains(&(*code).to_owned()),
                "{via:?} create {code}: {}",
                create.text
            );
            let put_uri = format!("/v1/users/{member}/memberships");
            let put = quickly(fx.via(via, "PUT", &put_uri, Some(list.clone()))).await;
            assert!(
                common::team::error_codes(&put).contains(&(*code).to_owned()),
                "{via:?} put {code}: {}",
                put.text
            );
        }
    }
    tx.commit().await.unwrap();
    assert!(fx.mail.received().is_empty());
    assert_eq!(fx.snapshot().await, before, "nothing is stored or changed");
    // The cap itself is admitted (distinct units are needed, so a list of one is the control).
    let ok = fx
        .key(
            "PUT",
            &format!("/v1/users/{member}/memberships"),
            Some(json!([entry(fx.org.unit)])),
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.text);
}

#[tokio::test]
async fn the_newest_row_of_an_address_is_an_index_scan_and_the_migration_is_idempotent() {
    let fx = Fx::new("keys-index").await;
    let address = fx.address("many");
    // Several thousand revoked invitations of one address.
    let mut tx = fx.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO invitations (id, organization_id, email, org_role, invited_by, token_hash,
             created_at, sent_at, expires_at, revoked_at)
         SELECT gen_random_uuid(), $1, $2, 'member', $3,
                sha256(convert_to(gen_random_uuid()::text, 'UTF8')),
                timestamptz '2026-01-01' + n * interval '1 minute',
                timestamptz '2026-01-01' + n * interval '1 minute',
                timestamptz '2026-01-08' + n * interval '1 minute',
                timestamptz '2026-01-02' + n * interval '1 minute'
         FROM generate_series(1, 4000) AS n",
    )
    .bind(fx.org.id.as_uuid())
    .bind(&address)
    .bind(fx.org.owner.as_uuid())
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("ANALYZE invitations")
        .execute(&mut *tx)
        .await
        .unwrap();
    let plan: Vec<String> = sqlx::query_scalar(
        "EXPLAIN SELECT id FROM invitations WHERE organization_id = $1 AND email = $2
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(fx.org.id.as_uuid())
    .bind(&address)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let plan = plan.join("\n");
    assert!(plan.contains("Index Scan"), "{plan}");
    assert!(plan.contains("invitations_address_history_idx"), "{plan}");
    assert!(plan.contains("Limit"), "{plan}");
    // A creation for that address still works, and a competing owner write that waits for the
    // organization lock while the create runs its first transaction is granted it within the
    // `lock_timeout` (both observed waiting, as in item 6).
    let competing = fx.member("seeded-competing").await;
    let (tx, pid) = fx.hold_organization().await;
    let create = fx.key(
        "POST",
        "/v1/invitations",
        Some(invitation_body(&address, "member")),
    );
    tokio::pin!(create);
    let (created, renamed) =
        queue_with_competing_patch(&fx, tx, pid, &mut create, competing, "Renamed seeded").await;
    assert_eq!(created.status, 201, "{}", created.text);
    assert_eq!(renamed.status, 200, "{}", renamed.text);

    // The create, commit, and revoke case on a second seeded address still fails with the
    // conflict: A observed the newest of thousands of revoked rows and is held; B creates and
    // is revoked; A answers `409` and no invitation is pending.
    let seeded = fx.address("many-too");
    {
        let mut tx = fx.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO invitations (id, organization_id, email, org_role, invited_by, token_hash,
                 created_at, sent_at, expires_at, revoked_at)
             SELECT gen_random_uuid(), $1, $2, 'member', $3,
                    sha256(convert_to(gen_random_uuid()::text, 'UTF8')),
                    timestamptz '2026-01-01' + n * interval '1 minute',
                    timestamptz '2026-01-01' + n * interval '1 minute',
                    timestamptz '2026-01-08' + n * interval '1 minute',
                    timestamptz '2026-01-02' + n * interval '1 minute'
             FROM generate_series(1, 4000) AS n",
        )
        .bind(fx.org.id.as_uuid())
        .bind(&seeded)
        .bind(fx.org.owner.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    let mut held = fx.mail.hold_next();
    let (a, ()) = tokio::join!(
        fx.key(
            "POST",
            "/v1/invitations",
            Some(invitation_body(&seeded, "member")),
        ),
        async {
            held.held().await;
            let b = fx
                .session(
                    &fx.admin_token,
                    "POST",
                    "/v1/invitations",
                    Some(invitation_body(&seeded, "member")),
                )
                .await;
            assert_eq!(b.status, 201, "{}", b.text);
            let revoked = fx
                .session(
                    &fx.admin_token,
                    "DELETE",
                    &format!("/v1/invitations/{}", b.json()["id"].as_str().unwrap()),
                    None,
                )
                .await;
            assert_eq!(revoked.status, 204, "{}", revoked.text);
            held.deliver();
        }
    );
    assert_problem(&a, 409, "conflict");
    assert!(fx.pending_for(&seeded).await.is_empty());

    // The index exists, is valid, has the column order, and its statement is idempotent.
    let definition: Vec<(String, bool)> = sqlx::query_as(
        "SELECT pg_get_indexdef(i.indexrelid), i.indisvalid FROM pg_index i
         JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relname = 'invitations_address_history_idx'",
    )
    .fetch_all(&fx.app.pool)
    .await
    .unwrap();
    assert_eq!(definition.len(), 1);
    assert!(definition[0].1);
    assert!(
        definition[0]
            .0
            .contains("(organization_id, email, created_at DESC)"),
        "{}",
        definition[0].0
    );
    sqlx::raw_sql(include_str!(
        "../../../migrations/20261222000000_invitations_address_history_idx.sql"
    ))
    .execute(&fx.app.pool)
    .await
    .unwrap();
}

// ---------------------------------------------------------------------------------------------
// Tenant isolation and grants (items 5 and 16).

#[tokio::test]
async fn a_key_reaches_only_its_own_organization_and_unit_keys_are_forbidden() {
    let fx = Fx::new("keys-tenants").await;
    let other = team::org(&fx.app, "keys-tenants-other").await;
    let foreign_member = testing::insert_user(
        &fx.app.pool,
        other.id,
        "member@keys-tenants-other.example",
        OrgRole::Member,
        None,
    )
    .await;
    let foreign = fx
        .session(
            &other.owner_token,
            "POST",
            "/v1/invitations",
            Some(invitation_body(
                "pending@keys-tenants-other.example",
                "member",
            )),
        )
        .await;
    assert_eq!(foreign.status, 201, "{}", foreign.text);
    let foreign_invitation = foreign.json()["id"].as_str().unwrap().to_owned();
    let mails = fx.mail.received().len();
    let snapshot_of = |org: ats_core::ids::OrganizationId| {
        let pool = fx.app.pool.clone();
        async move {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
                .bind(org.to_string())
                .execute(&mut *tx)
                .await
                .unwrap();
            let rows: Vec<String> = sqlx::query_scalar(
                "SELECT concat_ws('|', id, org_role, display_name, status) FROM users",
            )
            .fetch_all(&mut *tx)
            .await
            .unwrap();
            let invitations: Vec<String> = sqlx::query_scalar(
                "SELECT concat_ws('|', id, encode(token_hash, 'hex'), revoked_at) FROM invitations",
            )
            .fetch_all(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
            format!("{rows:?}{invitations:?}")
        }
    };
    let before = snapshot_of(other.id).await;
    let own = fx.member("own").await;
    let unit_in_other = other.unit;
    let cases: Vec<(&str, String, Option<Value>)> = vec![
        (
            "PATCH",
            format!("/v1/users/{foreign_member}"),
            Some(json!({ "display_name": "X" })),
        ),
        (
            "PUT",
            format!("/v1/users/{foreign_member}/memberships"),
            Some(json!([])),
        ),
        (
            "POST",
            format!("/v1/users/{foreign_member}/deactivate"),
            None,
        ),
        (
            "POST",
            format!("/v1/users/{foreign_member}/reactivate"),
            None,
        ),
        (
            "POST",
            format!("/v1/invitations/{foreign_invitation}/resend"),
            None,
        ),
        (
            "DELETE",
            format!("/v1/invitations/{foreign_invitation}"),
            None,
        ),
        (
            "POST",
            "/v1/invitations".to_owned(),
            Some(json!({
                "email": fx.address("foreign-unit"),
                "org_role": "member",
                "memberships": [{ "business_unit_id": unit_in_other, "role": "recruiter" }],
            })),
        ),
        (
            "PUT",
            format!("/v1/users/{own}/memberships"),
            Some(json!([{ "business_unit_id": unit_in_other, "role": "recruiter" }])),
        ),
    ];
    for (method, uri, body) in cases {
        let response = fx.key(method, &uri, body).await;
        assert_problem(&response, 404, "not-found");
    }
    assert_eq!(snapshot_of(other.id).await, before);
    assert_eq!(fx.mail.received().len(), mails);

    // Every grant kind of a business unit key is forbidden on every operation that needs
    // `users.manage`, on local targets.
    let local = fx
        .key(
            "POST",
            "/v1/invitations",
            Some(invitation_body(&fx.address("local"), "member")),
        )
        .await;
    let local_id = local.json()["id"].as_str().unwrap().to_owned();
    for role in ["recruiter", "hiring_manager", "interviewer"] {
        let (_, key) = create_key(
            &fx.app,
            &fx.org.owner_token,
            json!({ "role": role, "business_unit_id": fx.org.unit }),
        )
        .await;
        let operations: Vec<(&str, String, Option<Value>)> = vec![
            ("GET", "/v1/invitations".to_owned(), None),
            (
                "POST",
                "/v1/invitations".to_owned(),
                Some(invitation_body(&fx.address("unit-key"), "member")),
            ),
            ("POST", format!("/v1/invitations/{local_id}/resend"), None),
            ("DELETE", format!("/v1/invitations/{local_id}"), None),
            (
                "PATCH",
                format!("/v1/users/{own}"),
                Some(json!({ "display_name": "X" })),
            ),
            (
                "PUT",
                format!("/v1/users/{own}/memberships"),
                Some(json!([])),
            ),
            ("POST", format!("/v1/users/{own}/deactivate"), None),
            ("POST", format!("/v1/users/{own}/reactivate"), None),
        ];
        for (method, uri, body) in operations {
            let response = key_request(&fx.app, &key, method, &uri, body).await;
            assert_problem(&response, 403, "forbidden");
        }
    }
    assert_eq!(fx.pending_for(&fx.address("unit-key")).await.len(), 0);
}

#[tokio::test]
async fn an_invitation_request_that_lost_its_credential_while_waiting_sends_nothing() {
    use ats_core::auth::sessions;
    let fx = Fx::new("keys-first-guard").await;
    let now = common::start_time();
    let pending = fx
        .session(
            &fx.org.owner_token,
            "POST",
            "/v1/invitations",
            Some(invitation_body(&fx.address("pending"), "member")),
        )
        .await;
    let pending_id = pending.json()["id"].as_str().unwrap().to_owned();
    let mails = fx.mail.received().len();
    for loss in ["revoke-key", "sign-out", "demote", "deactivate"] {
        for operation in ["create", "resend", "revoke"] {
            let user = testing::insert_user(
                &fx.app.pool,
                fx.org.id,
                &fx.address(&format!("g-{loss}-{operation}")),
                OrgRole::Admin,
                None,
            )
            .await;
            let token = testing::insert_session(&fx.app.pool, fx.org.id, user, now).await;
            let principal = sessions::resolve(&fx.app.pool, &token, now)
                .await
                .unwrap()
                .unwrap()
                .0;
            let (key_id, key) =
                create_key(&fx.app, &fx.org.owner_token, json!({ "role": "admin" })).await;
            let (method, uri, body) = match operation {
                "create" => (
                    "POST",
                    "/v1/invitations".to_owned(),
                    Some(invitation_body(&fx.address("never"), "member")),
                ),
                "resend" => ("POST", format!("/v1/invitations/{pending_id}/resend"), None),
                _ => ("DELETE", format!("/v1/invitations/{pending_id}"), None),
            };
            let before = fx.invitations_state().await;
            let (mut tx, pid) = fx.hold_organization().await;
            let request = async {
                if loss == "revoke-key" {
                    key_request(&fx.app, &key, method, &uri, body.clone()).await
                } else {
                    fx.session(token.cookie_value(), method, &uri, body.clone())
                        .await
                }
            };
            let (response, ()) = tokio::join!(request, async {
                testing::until_someone_waits_on(&fx.app.pool, pid).await;
                match loss {
                    "revoke-key" => {
                        repo::api_keys::revoke(
                            &mut tx,
                            ats_core::ids::ApiKeyId::from_uuid(
                                uuid::Uuid::parse_str(&key_id).unwrap(),
                            ),
                            now,
                        )
                        .await
                        .unwrap();
                    }
                    "sign-out" => {
                        repo::sessions::revoke(&mut tx, principal.session_id(), now)
                            .await
                            .unwrap();
                    }
                    "demote" => {
                        repo::users::update(&mut tx, user, "Demoted", OrgRole::Member)
                            .await
                            .unwrap();
                    }
                    _ => {
                        repo::users::set_status(
                            &mut tx,
                            user,
                            ats_core::auth::UserStatus::Deactivated,
                        )
                        .await
                        .unwrap();
                        repo::sessions::revoke_for_user(&mut tx, user, None, now)
                            .await
                            .unwrap();
                    }
                }
                tx.commit().await.unwrap();
            });
            let (status, slug) = if loss == "demote" {
                (403, "forbidden")
            } else {
                (401, "unauthenticated")
            };
            assert_problem(&response, status, slug);
            assert_eq!(fx.invitations_state().await, before, "{loss} {operation}");
            assert_eq!(fx.mail.received().len(), mails, "{loss} {operation}");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Bounded work under the locks (item 14 (n)): the statements a request runs do not grow with
// its membership list.

const CAP: usize = 100;

fn memberships_of(units: &[ats_core::ids::BusinessUnitId]) -> Value {
    json!(
        units
            .iter()
            .map(|unit| json!({ "business_unit_id": unit, "role": "recruiter" }))
            .collect::<Vec<_>>()
    )
}

/// The organization's first unit and `extra` more.
async fn units(fx: &Fx, total: usize) -> Vec<ats_core::ids::BusinessUnitId> {
    let mut units = vec![fx.org.unit];
    for index in 1..total {
        units.push(
            testing::create_business_unit(&fx.app.pool, fx.org.id, &format!("Bounded {index}"))
                .await,
        );
    }
    units
}

/// Returns once the double holds the send of `request`; the request never answers before.
async fn until_held<F>(request: &mut F, held: &mut team::HeldSend)
where
    F: std::future::Future<Output = TestResponse> + Unpin,
{
    tokio::select! {
        _ = request => panic!("the send is held"),
        () = held.held() => {}
    }
}

/// A competing team write: an owner session's display-name `PATCH` on `target`.
async fn competing_patch(fx: &Fx, target: UserId, name: &str) -> TestResponse {
    let uri = format!("/v1/users/{target}");
    fx.session(
        &fx.org.owner_token,
        "PATCH",
        &uri,
        Some(json!({ "display_name": name })),
    )
    .await
}

/// The organization lock is held by `tx` (the backend `pid`). Observes `request` waiting for it,
/// then a competing display-name `PATCH` of `target` waiting behind it, releases the lock, and
/// returns both answers: the `PATCH` is granted the lock after the request's transaction, within
/// the `lock_timeout`.
async fn queue_with_competing_patch<F>(
    fx: &Fx,
    tx: ats_core::tenancy::TenantTx,
    pid: i32,
    request: &mut F,
    target: UserId,
    name: &str,
) -> (TestResponse, TestResponse)
where
    F: std::future::Future<Output = TestResponse> + Unpin,
{
    tokio::select! {
        _ = &mut *request => panic!("the request waits for the lock"),
        () = testing::until_waiters_on(&fx.app.pool, pid, 1) => {}
    }
    let patch = competing_patch(fx, target, name);
    tokio::pin!(patch);
    tokio::select! {
        _ = &mut *request => panic!("the request waits for the lock"),
        _ = &mut patch => panic!("the competing write waits for the lock"),
        () = testing::until_waiters_on(&fx.app.pool, pid, 2) => {}
    }
    tx.commit().await.unwrap();
    tokio::join!(request, patch)
}

/// The statements of the first and of the second transaction of one `POST /v1/invitations`: the
/// send is held between them.
async fn issuance_statements(fx: &Fx, via: Via, address: &str, memberships: Value) -> (u64, u64) {
    let mut held = fx.mail.hold_next();
    let request = fx.via(
        via,
        "POST",
        "/v1/invitations",
        Some(json!({ "email": address, "org_role": "member", "memberships": memberships })),
    );
    tokio::pin!(request);
    let start = statements();
    let first;
    tokio::select! {
        _ = &mut request => panic!("the send is held"),
        () = held.held() => { first = statements() - start; }
    }
    held.deliver();
    let response = request.await;
    assert_eq!(response.status, 201, "{}", response.text);
    (first, statements() - start - first)
}

#[tokio::test]
async fn the_work_under_the_locks_does_not_grow_with_the_membership_list() {
    let fx = Fx::new("keys-bounded").await;
    let units = units(&fx, CAP + 50).await;
    let stored_long: Vec<_> = units
        .iter()
        .map(|unit| (*unit, BusinessUnitRole::Recruiter))
        .collect();
    assert!(stored_long.len() > CAP);
    let competing = fx.member("competing").await;

    // `POST /v1/invitations`, from an admin session and with the key: two transactions with the
    // same statements for one entry and for the cap, and a competing owner write is served.
    for via in BOTH {
        let label = format!("{via:?}").to_lowercase();
        // A first request writes the key's due `last_used_at`; the counted ones do not.
        let warm = fx.address(&format!("warm-{label}"));
        issuance_statements(&fx, via, &warm, json!([])).await;
        let one = issuance_statements(
            &fx,
            via,
            &fx.address(&format!("one-{label}")),
            memberships_of(&units[..1]),
        )
        .await;
        // The first transaction: the lock is held, the request and then a competing write wait
        // for it (both observed), and both are served.
        let competing_name = format!("Renamed {label}");
        let (tx, pid) = fx.hold_organization().await;
        let request = fx.via(
            via,
            "POST",
            "/v1/invitations",
            Some(json!({
                "email": fx.address(&format!("cap-{label}")),
                "org_role": "member",
                "memberships": memberships_of(&units[..CAP]),
            })),
        );
        tokio::pin!(request);
        let (response, renamed) =
            queue_with_competing_patch(&fx, tx, pid, &mut request, competing, &competing_name)
                .await;
        assert_eq!(response.status, 201, "{}", response.text);
        assert_eq!(
            renamed.status, 200,
            "a competing write gets the lock: {}",
            renamed.text
        );
        // The second transaction: the send is held, the lock is taken, and the same follows.
        let mut held = fx.mail.hold_next();
        let request = fx.via(
            via,
            "POST",
            "/v1/invitations",
            Some(json!({
                "email": fx.address(&format!("cap3-{label}")),
                "org_role": "member",
                "memberships": memberships_of(&units[..CAP]),
            })),
        );
        tokio::pin!(request);
        until_held(&mut request, &mut held).await;
        let (tx, pid) = fx.hold_organization().await;
        held.deliver();
        let (response, renamed) = queue_with_competing_patch(
            &fx,
            tx,
            pid,
            &mut request,
            competing,
            &format!("Renamed twice {label}"),
        )
        .await;
        assert_eq!(response.status, 201, "{}", response.text);
        assert_eq!(renamed.status, 200, "{}", renamed.text);
        assert!(
            one.0 > 0 && one.1 > 0,
            "the counter sees both transactions: {one:?}"
        );
        // The second transaction is counted on its own, without the competing write.
        let again = issuance_statements(
            &fx,
            via,
            &fx.address(&format!("cap2-{label}")),
            memberships_of(&units[..CAP]),
        )
        .await;
        assert_eq!(again, one, "{via:?}: both transactions, one entry or {CAP}");
    }

    // `PUT /v1/users/{id}/memberships`.
    let member = fx.member("replaced").await;
    for via in BOTH {
        let uri = format!("/v1/users/{member}/memberships");
        let warm = fx
            .via(via, "PUT", &uri, Some(memberships_of(&units[..1])))
            .await;
        assert_eq!(warm.status, 200, "{}", warm.text);
        let start = statements();
        let one = fx
            .via(via, "PUT", &uri, Some(memberships_of(&units[..1])))
            .await;
        assert_eq!(one.status, 200, "{}", one.text);
        let one_count = statements() - start;
        let (tx, pid) = fx.hold_organization().await;
        let request = fx.via(via, "PUT", &uri, Some(memberships_of(&units[..CAP])));
        tokio::pin!(request);
        let (many, renamed) = queue_with_competing_patch(
            &fx,
            tx,
            pid,
            &mut request,
            competing,
            &format!("Again {via:?}"),
        )
        .await;
        assert_eq!(many.status, 200, "{}", many.text);
        assert_eq!(renamed.status, 200, "{}", renamed.text);
        // The competing write adds its own statements: count the request alone again.
        let start = statements();
        let alone = fx
            .via(via, "PUT", &uri, Some(memberships_of(&units[..CAP])))
            .await;
        assert_eq!(alone.status, 200, "{}", alone.text);
        assert!(one_count > 0, "the counter sees the transaction");
        assert_eq!(statements() - start, one_count, "{via:?}: PUT");
    }

    // `POST /v1/invitations/accept`: one entry, the cap, and a longer list stored directly.
    let mut counts = Vec::new();
    for (label, list) in [("one", 1), ("cap", CAP)] {
        let created = fx
            .key(
                "POST",
                "/v1/invitations",
                Some(json!({
                    "email": fx.address(&format!("accept-{label}")),
                    "org_role": "member",
                    "memberships": memberships_of(&units[..list]),
                })),
            )
            .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let token = fx.last_token();
        let start = statements();
        let accepted =
            team::accept(&fx.app, &token, "Accepted Person", "a long password here").await;
        assert_eq!(accepted.status, 200, "{}", accepted.text);
        counts.push(statements() - start);
    }
    let (_, token) = testing::insert_invitation(
        &fx.app.pool,
        fx.org.id,
        fx.org.owner,
        &fx.address("accept-long"),
        OrgRole::Member,
        &stored_long,
        common::start_time(),
    )
    .await;
    let start = statements();
    let accepted = team::accept(
        &fx.app,
        token.expose(),
        "Accepted Person",
        "a long password here",
    )
    .await;
    assert_eq!(accepted.status, 200, "{}", accepted.text);
    counts.push(statements() - start);
    assert!(counts[0] > 0, "the counter sees the acceptance");
    assert!(
        counts.iter().all(|count| *count == counts[0]),
        "the same statements for one entry, the cap, and a longer stored list: {counts:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Permissions before conflicts (item 14 (r)) and a competing commit in progress (item 14 (s)).

#[tokio::test]
async fn a_caller_who_lost_the_permission_never_learns_of_a_conflict() {
    for competing in ["revoke", "resend"] {
        let fx = Fx::new(&format!("keys-perm-first-{competing}")).await;
        // The control runs first: the caller keeps `users.manage` and meets the same change.
        for keeps in [true, false] {
            let address = fx.address(&format!("contested-{keeps}"));
            let created = fx
                .session(
                    &fx.org.owner_token,
                    "POST",
                    "/v1/invitations",
                    Some(invitation_body(&address, "member")),
                )
                .await;
            assert_eq!(created.status, 201, "{}", created.text);
            let id = created.json()["id"].as_str().unwrap().to_owned();
            let resend_uri = format!("/v1/invitations/{id}/resend");
            let resent_before = event_lines(&fx, "team.invitation.resent").len();
            let mut held = fx.mail.hold_next();
            let (response, held_state) = tokio::join!(
                fx.session(&fx.admin_token, "POST", &resend_uri, None),
                async {
                    held.held().await;
                    if !keeps {
                        let demoted = fx
                            .session(
                                &fx.org.owner_token,
                                "PATCH",
                                &format!("/v1/users/{}", fx.admin),
                                Some(json!({ "org_role": "member" })),
                            )
                            .await;
                        assert_eq!(demoted.status, 200, "{}", demoted.text);
                    }
                    let other = if competing == "revoke" {
                        fx.session(
                            &fx.org.owner_token,
                            "DELETE",
                            &format!("/v1/invitations/{id}"),
                            None,
                        )
                        .await
                    } else {
                        fx.session(&fx.org.owner_token, "POST", &resend_uri, None)
                            .await
                    };
                    assert!(other.status == 200 || other.status == 204, "{}", other.text);
                    let state = fx.snapshot().await;
                    held.deliver();
                    state
                }
            );
            if keeps {
                assert_problem(&response, 409, "conflict");
            } else {
                assert_problem(&response, 403, "forbidden");
            }
            assert_eq!(
                fx.snapshot().await,
                held_state,
                "{competing}, keeps {keeps}: the refused resend writes nothing"
            );
            let owner_resend = usize::from(competing == "resend");
            assert_eq!(
                event_lines(&fx, "team.invitation.resent").len(),
                resent_before + owner_resend,
                "{competing}, keeps {keeps}: no success event for the caller"
            );
        }
    }
}

#[tokio::test]
async fn a_competing_commit_still_in_progress_makes_the_write_a_conflict() {
    for via in BOTH {
        let fx = Fx::new(&format!("keys-inprogress-{via:?}").to_lowercase()).await;
        for operation in ["resend", "replace"] {
            let address = fx.address(operation);
            let created = fx
                .via(
                    via,
                    "POST",
                    "/v1/invitations",
                    Some(invitation_body(&address, "member")),
                )
                .await;
            assert_eq!(created.status, 201, "{}", created.text);
            let id = created.json()["id"].as_str().unwrap().to_owned();
            let (method, uri, body) = if operation == "resend" {
                ("POST", format!("/v1/invitations/{id}/resend"), None)
            } else {
                (
                    "POST",
                    "/v1/invitations".to_owned(),
                    Some(invitation_body(&address, "member")),
                )
            };
            let rows_before = fx.invitations_state().await.len();
            let events_before = event_lines(&fx, "team.invitation.sent").len()
                + event_lines(&fx, "team.invitation.resent").len();

            // The request's send is held; meanwhile another writer rewrites the pending row's
            // token hash in a transaction that stays open.
            let mut held = fx.mail.hold_next();
            let other = ats_core::auth::link_token::LinkToken::generate();
            let (response, ()) = tokio::join!(fx.via(via, method, &uri, body), async {
                held.held().await;
                let mut tx = testing::tenant_tx(&fx.app.pool, fx.org.id).await;
                let hex: String = other
                    .hash()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                testing::execute_plain(
                    &mut tx,
                    &format!(
                        "UPDATE invitations SET token_hash = decode('{hex}', 'hex')
                         WHERE organization_id = '{}' AND id = '{id}'",
                        fx.org.id
                    ),
                )
                .await;
                let pid = testing::backend_pid(&mut tx).await;
                held.deliver();
                // The write statement waits on the row; the other writer then commits.
                testing::until_someone_waits_on(&fx.app.pool, pid).await;
                tx.commit().await.unwrap();
            });
            assert_problem(&response, 409, "conflict");
            // Nothing of the request was written: no new row, no success event, and the other
            // writer's token is the stored one.
            assert_eq!(
                fx.invitations_state().await.len(),
                rows_before,
                "{operation}"
            );
            assert_eq!(
                event_lines(&fx, "team.invitation.sent").len()
                    + event_lines(&fx, "team.invitation.resent").len(),
                events_before,
                "{operation}: no success event"
            );
            assert_eq!(fx.pending_for(&address).await.len(), 1);
            assert!(
                fx.accepts(other.expose()).await,
                "{operation}: the other token"
            );
            fx.is_dead(&fx.last_token()).await;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Replacement and resend provenance (item 8).

#[tokio::test]
async fn a_replacement_is_bound_to_its_ids_and_names_what_it_replaced() {
    for via in BOTH {
        let fx = Fx::new(&format!("keys-replace-{via:?}").to_lowercase()).await;
        let address = fx.address("twice");
        let first = fx
            .via(
                via,
                "POST",
                "/v1/invitations",
                Some(invitation_body(&address, "member")),
            )
            .await;
        assert_eq!(first.status, 201, "{}", first.text);
        let first_id = first.json()["id"].as_str().unwrap().to_owned();
        let first_token = fx.last_token();
        let second = fx
            .via(
                via,
                "POST",
                "/v1/invitations",
                Some(invitation_body(&address, "member")),
            )
            .await;
        assert_eq!(second.status, 201, "{}", second.text);
        let second_id = second.json()["id"].as_str().unwrap().to_owned();
        let second_token = fx.last_token();
        fx.is_dead(&first_token).await;

        let lines = event_lines(&fx, "team.invitation.sent");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            !has_field(&lines[0], "replaced_invitation_id"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].contains(&format!("replaced_invitation_id={first_id}")),
            "{}",
            lines[1]
        );
        for line in &lines {
            match via {
                Via::Key => {
                    assert!(
                        has_field(line, "api_key_id") && !has_field(line, "user_id"),
                        "{line}"
                    );
                }
                Via::Admin => {
                    assert!(
                        line.contains(&format!("user_id={}", fx.admin))
                            && !has_field(line, "api_key_id"),
                        "{line}"
                    );
                }
            }
        }
        assert!(event_lines(&fx, "team.invitation.revoked").is_empty());

        // A revocation is bound to its ID: the replaced ID is gone, and the replacement stays.
        let gone = fx
            .via(via, "DELETE", &format!("/v1/invitations/{first_id}"), None)
            .await;
        assert_problem(&gone, 404, "not-found");
        assert_eq!(fx.pending_for(&address).await.len(), 1);
        assert!(fx.accepts(&second_token).await);

        // After a resend the same ID revokes the row with the new token.
        let resent = fx
            .via(
                via,
                "POST",
                &format!("/v1/invitations/{second_id}/resend"),
                None,
            )
            .await;
        assert_eq!(resent.status, 200, "{}", resent.text);
        let resent_token = fx.last_token();
        let revoked = fx
            .via(via, "DELETE", &format!("/v1/invitations/{second_id}"), None)
            .await;
        assert_eq!(revoked.status, 204, "{}", revoked.text);
        fx.is_dead(&resent_token).await;
        assert!(fx.pending_for(&address).await.is_empty());
    }
}

#[tokio::test]
async fn a_key_resend_keeps_the_original_inviter() {
    let fx = Fx::new("keys-provenance").await;
    // User A (an admin with a session) invites; the key was created by the owner, user B.
    let address = fx.address("provenance");
    let created = fx
        .session(
            &fx.admin_token,
            "POST",
            "/v1/invitations",
            Some(invitation_body(&address, "member")),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    assert_eq!(created.json()["invited_by"], fx.admin.to_string());
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let resent = fx
        .key("POST", &format!("/v1/invitations/{id}/resend"), None)
        .await;
    assert_eq!(resent.status, 200, "{}", resent.text);
    assert_eq!(resent.json()["invited_by"], fx.admin.to_string());
    let stored = fx
        .rows(&format!(
            "SELECT invited_by::text FROM invitations WHERE organization_id = $1 AND id = '{id}'"
        ))
        .await;
    assert_eq!(stored, vec![fx.admin.to_string()]);
    let lines = event_lines(&fx, "team.invitation.resent");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(has_field(&lines[0], "api_key_id"));
    assert!(!has_field(&lines[0], "user_id"));
    for user in [fx.admin, fx.org.owner] {
        assert!(!lines[0].contains(&user.to_string()), "{}", lines[0]);
    }
    assert_eq!(event_lines(&fx, "team.invitation.sent").len(), 1);
}

// ---------------------------------------------------------------------------------------------
// Uncertain delivery (item 14 (g)).

type Operation = (&'static str, String, Option<Value>, Option<String>);

/// A request of `operation` (`create`, `replace`, or `resend`) for `address`, with the link a
/// replacement or a resend supersedes.
async fn prepare(fx: &Fx, operation: &str, address: &str) -> Operation {
    if operation == "create" {
        return (
            "POST",
            "/v1/invitations".to_owned(),
            Some(invitation_body(address, "member")),
            None,
        );
    }
    let created = fx
        .session(
            &fx.admin_token,
            "POST",
            "/v1/invitations",
            Some(invitation_body(address, "member")),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let previous = Some(fx.last_token());
    if operation == "replace" {
        (
            "POST",
            "/v1/invitations".to_owned(),
            Some(invitation_body(address, "member")),
            previous,
        )
    } else {
        (
            "POST",
            format!("/v1/invitations/{id}/resend"),
            None,
            previous,
        )
    }
}

fn succeeded(response: &TestResponse) {
    assert!(
        response.status == 200 || response.status == 201,
        "{}",
        response.text
    );
}

#[tokio::test]
async fn the_mailed_link_works_only_once_the_second_transaction_commits() {
    let fx = Fx::new("keys-uncertain").await;
    for via in BOTH {
        for operation in ["create", "replace", "resend"] {
            let address = fx.address(&format!("u-{via:?}-{operation}").to_lowercase());
            let (method, uri, body, previous) = prepare(&fx, operation, &address).await;
            let mut held = fx.mail.hold_next();
            let request = fx.via(via, method, &uri, body);
            tokio::pin!(request);
            tokio::select! {
                _ = &mut request => panic!("the send is held"),
                () = held.held() => {}
            }
            // The email is accepted; a separate transaction keeps the second one from
            // committing.
            let (tx, pid) = fx.hold_organization().await;
            held.deliver();
            let (response, ()) = tokio::join!(request, async {
                testing::until_someone_waits_on(&fx.app.pool, pid).await;
                fx.is_dead(&fx.last_token()).await;
                if let Some(previous) = &previous {
                    assert!(fx.accepts(previous).await, "the previous link still works");
                }
                assert_eq!(
                    fx.pending_for(&address).await.len(),
                    usize::from(previous.is_some()),
                    "the pending list shows only committed rows"
                );
                tx.commit().await.unwrap();
            });
            succeeded(&response);
            assert!(
                fx.accepts(&fx.last_token()).await,
                "{operation}: after the commit"
            );
            if let Some(previous) = &previous {
                fx.is_dead(previous).await;
            }
            assert_eq!(fx.pending_for(&address).await.len(), 1);
        }
    }
}

/// Makes every write to an invitation of `fx`'s organization fail, as a fault in the second
/// transaction does; the guard lifts it.
struct InjectedFailure<'a> {
    fx: &'a Fx,
    name: String,
}

impl<'a> InjectedFailure<'a> {
    async fn inject(fx: &'a Fx) -> Self {
        let name = format!("fail_invitation_writes_{}", fx.org.id.as_uuid().simple());
        sqlx::raw_sql(&format!(
            "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE EXCEPTION 'injected failure'; END $$;
             CREATE TRIGGER {name} BEFORE INSERT OR UPDATE ON invitations
             FOR EACH ROW WHEN (NEW.organization_id = '{}') EXECUTE FUNCTION {name}();",
            fx.org.id
        ))
        .execute(&fx.app.pool)
        .await
        .unwrap();
        Self { fx, name }
    }

    async fn lift(self) {
        sqlx::raw_sql(&format!(
            "DROP TRIGGER {0} ON invitations; DROP FUNCTION {0}();",
            self.name
        ))
        .execute(&self.fx.app.pool)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_failure_after_the_email_was_accepted_changes_nothing_and_a_repeat_succeeds() {
    let fx = Fx::new("keys-injected").await;
    for via in BOTH {
        for operation in ["create", "replace", "resend"] {
            let address = fx.address(&format!("f-{via:?}-{operation}").to_lowercase());
            let (method, uri, body, previous) = prepare(&fx, operation, &address).await;
            let state = fx.invitations_state().await;
            let events = event_lines(&fx, "team.invitation.sent").len()
                + event_lines(&fx, "team.invitation.resent").len();
            let mails = fx.mail.received().len();
            let mut held = fx.mail.hold_next();
            let request = fx.via(via, method, &uri, body.clone());
            tokio::pin!(request);
            tokio::select! {
                _ = &mut request => panic!("the send is held"),
                () = held.held() => {}
            }
            let failure = InjectedFailure::inject(&fx).await;
            held.deliver();
            let response = request.await;
            failure.lift().await;
            assert_eq!(response.status, 500, "{operation}: {}", response.text);
            assert_eq!(
                fx.mail.received().len(),
                mails + 1,
                "the email was accepted"
            );
            assert_eq!(
                fx.invitations_state().await,
                state,
                "{operation}: nothing changed"
            );
            assert_eq!(
                event_lines(&fx, "team.invitation.sent").len()
                    + event_lines(&fx, "team.invitation.resent").len(),
                events,
                "{operation}: no success event"
            );
            fx.is_dead(&fx.last_token()).await;
            if let Some(previous) = &previous {
                assert!(fx.accepts(previous).await);
            }

            // The same request repeated succeeds, with a working link.
            let again = fx.via(via, method, &uri, body).await;
            succeeded(&again);
            assert!(fx.accepts(&fx.last_token()).await);
            if let Some(previous) = &previous {
                fx.is_dead(previous).await;
            }
        }
    }
}

#[tokio::test]
async fn a_lost_acknowledgment_leaves_the_commit_and_a_repeat_issues_a_third_link() {
    let fx = Fx::new("keys-lost-ack").await;
    let fault = team::CommitFault::start(&fx.app).await;
    for operation in ["replace", "resend"] {
        let address = fx.address(&format!("ack-{operation}"));
        let (method, uri, body, previous) = prepare(&fx, operation, &address).await;
        let previous = previous.unwrap();
        let mut held = fx.mail.hold_next();
        let request = common::call(&fault.router, method, &uri, &fx.admin_token, body.clone());
        tokio::pin!(request);
        tokio::select! {
            _ = &mut request => panic!("the send is held"),
            () = held.held() => {}
        }
        fault.arm();
        held.deliver();
        let lost = request.await;
        assert!(fault.spent(), "the commit was seen");
        assert!(
            lost.status.as_u16() >= 500,
            "{operation}: the requester gets no success body: {} {}",
            lost.status,
            lost.text
        );
        // The commit was applied: the new link works and the previous one does not.
        let second = fx.last_token();
        assert!(fx.accepts(&second).await, "{operation}: the mailed link");
        fx.is_dead(&previous).await;
        assert_eq!(fx.pending_for(&address).await.len(), 1);

        // Repeating issues a third link: only the last committed issuance works.
        let again = fx.via(Via::Admin, method, &uri, body).await;
        succeeded(&again);
        let third = fx.last_token();
        assert_ne!(second, third);
        assert!(fx.accepts(&third).await);
        fx.is_dead(&second).await;
        fx.is_dead(&previous).await;
        assert_eq!(fx.pending_for(&address).await.len(), 1);
    }
}

#[tokio::test]
async fn the_pending_list_after_a_lost_acknowledgment_never_hides_a_taken_or_revoked_row() {
    let fx = Fx::new("keys-inconclusive").await;
    let fault = team::CommitFault::start(&fx.app).await;
    for operation in ["create", "resend"] {
        for resolution in ["accepted", "revoked"] {
            let address = fx.address(&format!("inc-{operation}-{resolution}"));
            // A creation is lost on its own; a resend is lost on an invitation that exists.
            let (method, uri, body, _) = prepare(
                &fx,
                if operation == "create" {
                    "create"
                } else {
                    "resend"
                },
                &address,
            )
            .await;
            let mut held = fx.mail.hold_next();
            let request = common::call(&fault.router, method, &uri, &fx.admin_token, body.clone());
            tokio::pin!(request);
            tokio::select! {
                _ = &mut request => panic!("the send is held"),
                () = held.held() => {}
            }
            fault.arm();
            held.deliver();
            let lost = request.await;
            assert!(
                fault.spent() && lost.status.as_u16() >= 500,
                "{}",
                lost.text
            );
            let mailed = fx.last_token();
            let pending = fx.pending_for(&address).await;
            assert_eq!(pending.len(), 1, "the committed row is pending");
            let id = pending[0]["id"].as_str().unwrap().to_owned();

            // Before the requester looks, the link is accepted, or the row is revoked.
            if resolution == "accepted" {
                let accepted =
                    team::accept(&fx.app, &mailed, "Taken Person", "a long password here").await;
                assert_eq!(accepted.status, 200, "{}", accepted.text);
            } else {
                let revoked = fx
                    .session(
                        &fx.admin_token,
                        "DELETE",
                        &format!("/v1/invitations/{id}"),
                        None,
                    )
                    .await;
                assert_eq!(revoked.status, 204, "{}", revoked.text);
            }
            assert!(fx.pending_for(&address).await.is_empty());

            let mails = fx.mail.received().len();
            let state = fx.invitations_state().await;
            let retried = fx.via(Via::Admin, method, &uri, body).await;
            match (operation, resolution) {
                ("resend", _) => {
                    assert_problem(&retried, 404, "not-found");
                    assert_eq!(fx.mail.received().len(), mails, "no send for the retry");
                    assert_eq!(fx.invitations_state().await, state);
                }
                ("create", "accepted") => {
                    assert_problem(&retried, 409, "conflict");
                    assert_eq!(fx.mail.received().len(), mails, "no send for the retry");
                    assert_eq!(fx.invitations_state().await, state);
                }
                _ => {
                    assert_eq!(retried.status, 201, "{}", retried.text);
                    assert!(fx.accepts(&fx.last_token()).await);
                    assert_eq!(fx.pending_for(&address).await.len(), 1);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Revoke versus replace or resend, in both orders (item 14 (h)).

/// A request of a case: the method, the path, and the body.
struct Req {
    method: &'static str,
    uri: String,
    body: Option<Value>,
}

impl Req {
    fn create(address: &str) -> Self {
        Self {
            method: "POST",
            uri: "/v1/invitations".to_owned(),
            body: Some(invitation_body(address, "member")),
        }
    }

    fn resend(id: &str) -> Self {
        Self {
            method: "POST",
            uri: format!("/v1/invitations/{id}/resend"),
            body: None,
        }
    }

    fn revoke(id: &str) -> Self {
        Self {
            method: "DELETE",
            uri: format!("/v1/invitations/{id}"),
            body: None,
        }
    }
}

/// Returns once `count` backends wait for the lock of the backend `pid`; `request` never answers
/// before.
async fn observe<A>(fx: &Fx, pid: i32, count: i64, request: &mut A)
where
    A: std::future::Future<Output = TestResponse> + Unpin,
{
    tokio::select! {
        _ = request => panic!("the request waits for the organization lock"),
        () = testing::until_waiters_on(&fx.app.pool, pid, count) => {}
    }
}

/// [`observe`] for two requests that both wait.
async fn observe_both<A, B>(fx: &Fx, pid: i32, count: i64, first: &mut A, second: &mut B)
where
    A: std::future::Future<Output = TestResponse> + Unpin,
    B: std::future::Future<Output = TestResponse> + Unpin,
{
    tokio::select! {
        _ = first => panic!("the first request waits for the organization lock"),
        _ = second => panic!("the second request waits for the organization lock"),
        () = testing::until_waiters_on(&fx.app.pool, pid, count) => {}
    }
}

/// Two requests queue for the organization lock behind a separate transaction, in the order the
/// case names, and the lock is released; the queue is FIFO, and the test observes each request
/// waiting before it starts the next. `held` is a request whose send the double holds, so it
/// waits at its second transaction; `other` waits at its first (its own send, if it has one, is
/// delivered at once). Returns the answers of `held` and of `other`.
async fn queued(
    fx: &Fx,
    held: (Via, &Req),
    other: (Via, &Req),
    held_first: bool,
) -> (TestResponse, TestResponse) {
    let mut hold = fx.mail.hold_next();
    let held_request = fx.via(held.0, held.1.method, &held.1.uri, held.1.body.clone());
    tokio::pin!(held_request);
    until_held(&mut held_request, &mut hold).await;
    let (tx, pid) = fx.hold_organization().await;
    let other_request = fx.via(other.0, other.1.method, &other.1.uri, other.1.body.clone());
    tokio::pin!(other_request);
    if held_first {
        hold.deliver();
        observe(fx, pid, 1, &mut held_request).await;
        observe_both(fx, pid, 2, &mut held_request, &mut other_request).await;
    } else {
        observe(fx, pid, 1, &mut other_request).await;
        hold.deliver();
        observe_both(fx, pid, 2, &mut held_request, &mut other_request).await;
    }
    tx.commit().await.unwrap();
    tokio::join!(held_request, other_request)
}

/// A pending `member` invitation to `address` made by the admin session: its ID and its link.
async fn issued(fx: &Fx, address: &str) -> (String, String) {
    let created = fx
        .session(
            &fx.admin_token,
            "POST",
            "/v1/invitations",
            Some(invitation_body(address, "member")),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    (
        created.json()["id"].as_str().unwrap().to_owned(),
        fx.last_token(),
    )
}

/// The stored token hash and `sent_at` of invitation `id`.
async fn token_state(fx: &Fx, id: &str) -> Vec<String> {
    fx.rows(&format!(
        "SELECT concat_ws('|', encode(token_hash, 'hex'), sent_at) FROM invitations
         WHERE organization_id = $1 AND id = '{id}'"
    ))
    .await
}

#[tokio::test]
async fn a_revocation_and_a_replacement_or_resend_commit_in_either_order() {
    let fx = Fx::new("keys-revoke-race").await;
    for via in BOTH {
        let tag = format!("{via:?}").to_lowercase();

        // Revoke first: the revocation holds the lock while the replacement, its email already
        // delivered, waits at its second transaction.
        let address = fx.address(&format!("revoke-first-{tag}"));
        let (id, old) = issued(&fx, &address).await;
        let sent = event_lines(&fx, "team.invitation.sent").len();
        let (replacement, revoked) = queued(
            &fx,
            (via, &Req::create(&address)),
            (Via::Admin, &Req::revoke(&id)),
            false,
        )
        .await;
        assert_eq!(revoked.status, 204, "{}", revoked.text);
        assert_problem(&replacement, 409, "conflict");
        let stored = fx
            .rows(&format!(
                "SELECT id::text FROM invitations WHERE organization_id = $1
                 AND email = '{address}'"
            ))
            .await;
        assert_eq!(stored, vec![id.clone()], "no invitation is inserted");
        assert!(fx.pending_for(&address).await.is_empty());
        let events = event_lines(&fx, "team.invitation.sent");
        assert_eq!(events.len(), sent, "no new success event");
        assert!(
            !events
                .iter()
                .any(|line| line.contains(&format!("replaced_invitation_id={id}"))),
            "{events:?}"
        );
        fx.is_dead(&fx.last_token()).await;
        fx.is_dead(&old).await;

        // Replacement first: the revocation of the old ID waits behind it and finds it gone. A
        // revocation never follows the address.
        let address = fx.address(&format!("replace-first-{tag}"));
        let (id, old) = issued(&fx, &address).await;
        let (replacement, revoked) = queued(
            &fx,
            (via, &Req::create(&address)),
            (Via::Admin, &Req::revoke(&id)),
            true,
        )
        .await;
        assert_eq!(replacement.status, 201, "{}", replacement.text);
        assert_problem(&revoked, 404, "not-found");
        let pending = fx.pending_for(&address).await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["id"], replacement.json()["id"]);
        assert!(fx.accepts(&fx.last_token()).await);
        fx.is_dead(&old).await;

        // Resend first: the resend commits, then the revocation of the same ID revokes the row
        // with the new token.
        let address = fx.address(&format!("resend-first-{tag}"));
        let (id, old) = issued(&fx, &address).await;
        let (resent, revoked) = queued(
            &fx,
            (via, &Req::resend(&id)),
            (Via::Admin, &Req::revoke(&id)),
            true,
        )
        .await;
        assert_eq!(resent.status, 200, "{}", resent.text);
        assert_eq!(revoked.status, 204, "{}", revoked.text);
        fx.is_dead(&fx.last_token()).await;
        fx.is_dead(&old).await;
        assert!(fx.pending_for(&address).await.is_empty());

        // Revoke first with a resend: the resend's email is delivered, it waits at its second
        // transaction while the revocation commits, and it answers `409`.
        let address = fx.address(&format!("revoke-first-resend-{tag}"));
        let (id, old) = issued(&fx, &address).await;
        let stored = token_state(&fx, &id).await;
        let (resent, revoked) = queued(
            &fx,
            (via, &Req::resend(&id)),
            (Via::Admin, &Req::revoke(&id)),
            false,
        )
        .await;
        assert_eq!(revoked.status, 204, "{}", revoked.text);
        assert_problem(&resent, 409, "conflict");
        assert_eq!(
            token_state(&fx, &id).await,
            stored,
            "the row keeps its earlier token hash and sent_at"
        );
        assert!(fx.pending_for(&address).await.is_empty());
        fx.is_dead(&fx.last_token()).await;
        fx.is_dead(&old).await;

        // The same resend after the revocation committed: `404`, and no send.
        let mails = fx.mail.received().len();
        let again = fx.via(via, "POST", &Req::resend(&id).uri, None).await;
        assert_problem(&again, 404, "not-found");
        assert_eq!(fx.mail.received().len(), mails, "the double saw no send");
    }
}

// ---------------------------------------------------------------------------------------------
// A response held after the commit (item 14 (i)), and delivery order (item 14 (k)).

async fn session_id_of(fx: &Fx, user: UserId) -> ats_core::ids::SessionId {
    let rows = fx
        .rows(&format!(
            "SELECT id::text FROM sessions WHERE organization_id = $1 AND user_id = '{user}'
             ORDER BY created_at, id LIMIT 1"
        ))
        .await;
    ats_core::ids::SessionId::from_uuid(uuid::Uuid::parse_str(&rows[0]).unwrap())
}

async fn session_times_of(
    fx: &Fx,
    session: ats_core::ids::SessionId,
) -> ats_core::repo::sessions::SessionTimes {
    let mut tx = testing::tenant_tx(&fx.app.pool, fx.org.id).await;
    let times = repo::sessions::lock_times(&mut tx, session)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    times
}

#[tokio::test]
async fn a_resend_whose_response_is_held_after_its_commit_never_hides_a_later_resend() {
    let fx = Fx::new("keys-held-response").await;
    let second = testing::insert_user(
        &fx.app.pool,
        fx.org.id,
        &fx.address("second-admin"),
        OrgRole::Admin,
        None,
    )
    .await;
    let second_token = common::session_for(&fx.app.pool, fx.org.id, second).await;
    let session = session_id_of(&fx, fx.admin).await;
    let start = common::start_time();
    for (round, clock_moves) in [(1_u64, true), (2, false)] {
        let address = fx.address(&format!("held-response-{round}"));
        let created = fx
            .session(
                &fx.org.owner_token,
                "POST",
                "/v1/invitations",
                Some(invitation_body(&address, "member")),
            )
            .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let id = created.json()["id"].as_str().unwrap().to_owned();
        let uri = format!("/v1/invitations/{id}/resend");

        // The first resend's session activity is due. The row of that session is held, so the
        // deferred activity write, which runs after the second transaction has ended, waits:
        // the response of the first resend is held after its commit.
        let due = start + Duration::from_secs(120 * round);
        fx.app.clock.set(due);
        let mut blocker = testing::tenant_tx(&fx.app.pool, fx.org.id).await;
        repo::sessions::share_times(&mut blocker, session)
            .await
            .unwrap()
            .unwrap();
        let pid = testing::backend_pid(&mut blocker).await;
        let first = fx.session(&fx.admin_token, "POST", &uri, None);
        tokio::pin!(first);
        tokio::select! {
            _ = &mut first => panic!("the response is held behind the activity write"),
            () = testing::until_someone_waits_on(&fx.app.pool, pid) => {}
        }
        let committed = token_state(&fx, &id).await;
        let first_link = fx.last_token();

        // Another admin session resends and observes the committed version.
        if clock_moves {
            fx.app.clock.set(due + Duration::from_secs(1));
        }
        let later = fx.session(&second_token, "POST", &uri, None).await;
        assert_eq!(later.status, 200, "{}", later.text);
        let later_link = fx.last_token();
        blocker.commit().await.unwrap();
        let earlier = first.await;
        assert_eq!(earlier.status, 200, "{}", earlier.text);

        assert!(fx.accepts(&later_link).await, "the second resend's link");
        fx.is_dead(&first_link).await;
        let mails: Vec<_> = fx
            .mail
            .received()
            .into_iter()
            .filter(|mail| mail.to == address)
            .collect();
        assert_eq!(mails.len(), 3);
        assert_ne!(mails[1].idempotency_key, mails[2].idempotency_key);
        assert_ne!(token_state(&fx, &id).await, committed, "a new token hash");
        if !clock_moves {
            let sent = |response: &TestResponse| -> jiff::Timestamp {
                response.json()["sent_at"]
                    .as_str()
                    .unwrap()
                    .parse()
                    .unwrap()
            };
            assert!(
                sent(&later) > sent(&earlier),
                "sent_at differs by at least one microsecond with the clock held: {} {}",
                sent(&earlier),
                sent(&later)
            );
        }
    }
}

/// Asserts that, of the emails of one invitation as they reached the inbox, only the one of the
/// issuance that is stored works, whichever arrived last.
async fn only_the_committed_issuance_works(fx: &Fx, id: &str, inbox: &[team::Received]) {
    let micros = fx
        .rows(&format!(
            "SELECT (extract(epoch FROM sent_at) * 1000000)::bigint::text FROM invitations
             WHERE organization_id = $1 AND id = '{id}'"
        ))
        .await;
    let committed = format!("invitation.{id}.{}.", micros[0]);
    assert!(
        inbox
            .iter()
            .any(|mail| mail.idempotency_key.starts_with(&committed)),
        "one email belongs to the committed issuance"
    );
    for mail in inbox {
        let belongs = mail.idempotency_key.starts_with(&committed);
        assert_eq!(
            fx.accepts(&mail.token()).await,
            belongs,
            "the link of {} works only if its issuance is the committed one",
            mail.idempotency_key
        );
    }
    assert!(
        !inbox
            .last()
            .unwrap()
            .idempotency_key
            .starts_with(&committed),
        "the email that arrived last is not the committed issuance"
    );
}

#[tokio::test]
async fn the_link_of_the_committed_issuance_works_whatever_email_arrives_last() {
    let fx = Fx::new("keys-delivery-order").await;

    // Two sequential resends; the double delivers their emails in the reverse of the commit
    // order, so the earlier issuance's email arrives last.
    for via in BOTH {
        let address = fx.address(&format!("order-{via:?}").to_lowercase());
        let (id, _) = issued(&fx, &address).await;
        for _ in 0..2 {
            let resent = fx.via(via, "POST", &Req::resend(&id).uri, None).await;
            assert_eq!(resent.status, 200, "{}", resent.text);
        }
        let mails: Vec<_> = fx
            .mail
            .received()
            .into_iter()
            .filter(|mail| mail.to == address)
            .collect();
        assert_eq!(mails.len(), 3);
        let inbox = [mails[2].clone(), mails[1].clone(), mails[0].clone()];
        only_the_committed_issuance_works(&fx, &id, &inbox).await;
    }

    // After a lost acknowledgment, the email of the lost request arrives after the email of
    // the successful repeat.
    let fault = team::CommitFault::start(&fx.app).await;
    let address = fx.address("order-lost");
    let (method, uri, body, _) = prepare(&fx, "resend", &address).await;
    let id = uri
        .trim_start_matches("/v1/invitations/")
        .trim_end_matches("/resend")
        .to_owned();
    let mut held = fx.mail.hold_next();
    let request = common::call(&fault.router, method, &uri, &fx.admin_token, body.clone());
    tokio::pin!(request);
    until_held(&mut request, &mut held).await;
    fault.arm();
    held.deliver();
    let lost = request.await;
    assert!(
        fault.spent() && lost.status.as_u16() >= 500,
        "{}",
        lost.text
    );
    let repeated = fx.via(Via::Admin, method, &uri, body).await;
    assert_eq!(repeated.status, 200, "{}", repeated.text);
    let mails: Vec<_> = fx
        .mail
        .received()
        .into_iter()
        .filter(|mail| mail.to == address)
        .collect();
    assert_eq!(mails.len(), 3);
    let inbox = [mails[2].clone(), mails[1].clone(), mails[0].clone()];
    only_the_committed_issuance_works(&fx, &id, &inbox).await;
}

// ---------------------------------------------------------------------------------------------
// The guarded transaction decides on committed rows (item 14 (q)).

#[tokio::test]
async fn a_creation_decides_on_committed_rows_when_the_database_defaults_to_repeatable_read() {
    let fx = overlap_fixture("keys-snapshot", true).await;
    let address = fx.address("snapshot");
    let mut held = fx.mail.hold_next();
    let request = fx.session(
        &fx.admin_token,
        "POST",
        "/v1/invitations",
        Some(invitation_body(&address, "member")),
    );
    tokio::pin!(request);
    until_held(&mut request, &mut held).await;

    // The second transaction has run its first statements and waits for the organization
    // lock, which a separate transaction holds. That transaction creates and revokes an
    // invitation to the address, then commits.
    let (mut tx, pid) = fx.hold_organization().await;
    held.deliver();
    tokio::select! {
        _ = &mut request => panic!("the second transaction waits for the lock"),
        () = testing::until_someone_waits_on(&fx.app.pool, pid) => {}
    }
    let now = common::start_time();
    let competing = ats_core::ids::InvitationId::new();
    let token = ats_core::auth::link_token::LinkToken::generate();
    repo::invitations::insert(
        &mut tx,
        &repo::invitations::NewInvitation {
            id: competing,
            email: &address,
            org_role: OrgRole::Member,
            memberships: &std::collections::BTreeMap::new(),
            invited_by: fx.admin,
            token_hash: token.hash(),
            now,
            expires_at: ats_core::auth::invitations::expiry(now),
        },
    )
    .await
    .unwrap();
    assert!(
        repo::invitations::revoke(&mut tx, competing, now)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    // The write reads the committed rows after it took the lock: its observed state changed.
    let response = request.await;
    assert_problem(&response, 409, "conflict");
    assert!(fx.pending_for(&address).await.is_empty());
    assert_eq!(
        fx.invitations_state().await.len(),
        1,
        "only the competing row"
    );
}

// ---------------------------------------------------------------------------------------------
// Late `401` extends no session and records no use (item 11).

/// Logs the id of every row of `table` that an `UPDATE` changes, in a table of `fx`'s database,
/// so a test counts the writes of a request.
async fn log_updates(fx: &Fx, table: &str) {
    sqlx::raw_sql(&format!(
        "CREATE TABLE IF NOT EXISTS update_log 
             (table_name text NOT NULL, organization_id uuid NOT NULL, row_id text NOT NULL);
         CREATE FUNCTION log_{table}_updates() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN INSERT INTO update_log VALUES (TG_TABLE_NAME, NEW.organization_id, NEW.id::text); RETURN NEW; END $$;
         CREATE TRIGGER log_{table}_updates AFTER UPDATE ON {table}
         FOR EACH ROW EXECUTE FUNCTION log_{table}_updates();"
    ))
    .execute(&fx.app.pool)
    .await
    .unwrap();
}

/// How many updates of the row `id` of `table` in `fx`'s organization [`log_updates`] has seen.
async fn updates_of(fx: &Fx, table: &str, id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM update_log
         WHERE table_name = $1 AND organization_id = $2 AND row_id = $3",
    )
    .bind(table)
    .bind(fx.org.id.as_uuid())
    .bind(id)
    .fetch_one(&fx.app.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_late_401_extends_no_session_and_a_valid_request_extends_it_once() {
    let due = common::start_time() + Duration::from_secs(120);
    for end in ["absolute-expiry", "sign-out"] {
        let fx = Fx::new(&format!("keys-late-{end}")).await;
        log_updates(&fx, "sessions").await;
        let session = session_id_of(&fx, fx.admin).await;
        // The session's activity update is due.
        fx.app.clock.set(due);
        let before = session_times_of(&fx, session).await;
        let address = fx.address("late-session");
        let mut held = fx.mail.hold_next();
        let request = fx.session(
            &fx.admin_token,
            "POST",
            "/v1/invitations",
            Some(invitation_body(&address, "member")),
        );
        tokio::pin!(request);
        until_held(&mut request, &mut held).await;
        if end == "absolute-expiry" {
            fx.app
                .clock
                .set(before.absolute_expires_at + Duration::from_secs(1));
        } else {
            let out = fx
                .session(&fx.admin_token, "DELETE", "/v1/auth/sessions/current", None)
                .await;
            assert!(out.status == 200 || out.status == 204, "{}", out.text);
        }
        held.deliver();
        let response = request.await;
        assert_problem(&response, 401, "unauthenticated");
        let after = session_times_of(&fx, session).await;
        assert_eq!(after.last_seen_at, before.last_seen_at, "{end}");
        assert_eq!(after.idle_expires_at, before.idle_expires_at, "{end}");
        let stored = fx
            .rows(&format!(
                "SELECT id::text FROM invitations WHERE organization_id = $1
                 AND email = '{address}'"
            ))
            .await;
        assert!(stored.is_empty(), "{end}: nothing stored");
        // The only write to the session is the sign-out itself.
        assert_eq!(
            updates_of(&fx, "sessions", &session.to_string()).await,
            i64::from(end == "sign-out"),
            "{end}"
        );
    }

    // Control: with the session still valid the request succeeds and the extension is written
    // exactly once, after the final check.
    let fx = Fx::new("keys-late-control-session").await;
    log_updates(&fx, "sessions").await;
    let session = session_id_of(&fx, fx.admin).await;
    fx.app.clock.set(due);
    let created = fx
        .session(
            &fx.admin_token,
            "POST",
            "/v1/invitations",
            Some(invitation_body(&fx.address("late-control"), "member")),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    assert_eq!(session_times_of(&fx, session).await.last_seen_at, due);
    assert_eq!(updates_of(&fx, "sessions", &session.to_string()).await, 1);
}

// ---------------------------------------------------------------------------------------------
// The invitation email of a key (item 8).

#[tokio::test]
async fn a_key_invitation_email_names_the_organization_and_no_person_or_key() {
    logs();
    let sender = team::MailpitSender::new();
    let app = AuthApp::with_email(sender.clone() as Arc<dyn EmailSender>).await;
    // The owner, "Owner Name" at owner@example.com, is user B and creates the key.
    let org = team::org(&app, "keys-mail").await;
    let alice_email = "alice.admin@keys-mail.example";
    let alice = testing::insert_user(&app.pool, org.id, alice_email, OrgRole::Admin, None).await;
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET display_name = 'Alice Admin' WHERE id = $1")
        .bind(alice.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let alice_token = common::session_for(&app.pool, org.id, alice).await;
    let created = common::call(
        &app.router,
        "POST",
        "/v1/api-keys",
        &org.owner_token,
        Some(json!({ "name": "Deploy Robot", "grant": { "role": "admin" } })),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let key = created.json()["key"].as_str().unwrap().to_owned();

    let names_only_the_organization = |mail: &ats_core::testing::mailpit::MailpitMessage| {
        let everything = format!(
            "{} {} {} {} {} {} {}",
            mail.from.name,
            mail.from.address,
            mail.reply_to
                .iter()
                .map(|a| format!("{} {}", a.name, a.address))
                .collect::<Vec<_>>()
                .join(" "),
            mail.subject,
            mail.text,
            mail.html,
            mail.headers
                .iter()
                .filter(|(name, _)| !name.eq_ignore_ascii_case("received"))
                .map(|(name, values)| format!("{name}: {}", values.join(" ")))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        assert!(mail.subject.contains("keys-mail Inc."), "{}", mail.subject);
        assert!(mail.text.contains("keys-mail Inc."), "{}", mail.text);
        for private in [
            "Owner Name",
            "owner@example.com",
            "Alice Admin",
            alice_email,
            "Deploy Robot",
        ] {
            assert!(
                !everything.contains(private),
                "the email must not contain {private}: {everything}"
            );
        }
    };

    // Creation by the key.
    let by_key = key_request(
        &app,
        &key,
        "POST",
        "/v1/invitations",
        Some(invitation_body("created@keys-mail.example", "member")),
    )
    .await;
    assert_eq!(by_key.status, 201, "{}", by_key.text);
    names_only_the_organization(&sender.last().await);

    // User A invites with a session (the control: that email names A) and the key resends it.
    let by_alice = common::call(
        &app.router,
        "POST",
        "/v1/invitations",
        &alice_token,
        Some(invitation_body("resent@keys-mail.example", "member")),
    )
    .await;
    assert_eq!(by_alice.status, 201, "{}", by_alice.text);
    let control = sender.last().await;
    assert!(control.text.contains("Alice Admin"), "{}", control.text);
    let id = by_alice.json()["id"].as_str().unwrap().to_owned();
    let resent = key_request(
        &app,
        &key,
        "POST",
        &format!("/v1/invitations/{id}/resend"),
        None,
    )
    .await;
    assert_eq!(resent.status, 200, "{}", resent.text);
    names_only_the_organization(&sender.last().await);
}
