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
        assert!(!users.is_empty(), "the snapshot reads the organization's rows");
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
        assert_problem(
            &team::lookup(&self.app, token).await,
            400,
            "invalid-token",
        );
    }
}

#[derive(Debug, Clone, Copy)]
enum Via {
    Key,
    Admin,
}

const BOTH: [Via; 2] = [Via::Key, Via::Admin];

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
    common::send(&app.router, common::from_peer(request, common::PEER)).await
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
    static LOGS: std::sync::OnceLock<CapturedLogs> = std::sync::OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = CapturedLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one global subscriber");
        logs
    })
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
    let revoked = fx.key("DELETE", &format!("/v1/invitations/{id}"), None).await;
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
        fx.key("POST", &format!("{uri}/deactivate"), None).await.status,
        200
    );
    assert_eq!(
        fx.key("POST", &format!("{uri}/reactivate"), None).await.status,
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
    let before = fx.snapshot().await;
    let mails = fx.mail.received().len();

    let cases: Vec<(&str, String, Option<Value>)> = vec![
        ("POST", "/v1/invitations".into(), Some(invitation_body(&fx.address("a1"), "admin"))),
        ("POST", "/v1/invitations".into(), Some(invitation_body(&fx.address("a2"), "owner"))),
        // A `member` invitation replaces a pending one: exact, other case with spaces.
        ("POST", "/v1/invitations".into(), Some(invitation_body(&pending_admin, "member"))),
        ("POST", "/v1/invitations".into(), Some(invitation_body(&pending_owner, "member"))),
        (
            "POST",
            "/v1/invitations".into(),
            Some(invitation_body(&format!("  {}  ", pending_admin.to_uppercase()), "member")),
        ),
        ("POST", format!("/v1/invitations/{admin_invitation}/resend"), None),
        ("POST", format!("/v1/invitations/{owner_invitation}/resend"), None),
        ("DELETE", format!("/v1/invitations/{admin_invitation}"), None),
        ("DELETE", format!("/v1/invitations/{owner_invitation}"), None),
        ("PATCH", format!("/v1/users/{member}"), Some(json!({ "org_role": "admin" }))),
        ("PATCH", format!("/v1/users/{member}"), Some(json!({ "org_role": "owner" }))),
        ("PATCH", format!("/v1/users/{admin_user}"), Some(json!({ "display_name": "Renamed" }))),
        ("PATCH", format!("/v1/users/{admin_user}"), Some(json!({ "org_role": "member" }))),
        ("PATCH", format!("/v1/users/{owner}"), Some(json!({ "display_name": "Renamed" }))),
        ("PUT", format!("/v1/users/{admin_user}/memberships"), Some(json!([]))),
        ("PUT", format!("/v1/users/{owner}/memberships"), Some(json!([]))),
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
    fx.app.clock.set(common::start_time() + Duration::from_secs(8 * 24 * 3600));
    let expired = fx
        .key("POST", "/v1/invitations", Some(invitation_body(&pending_admin, "member")))
        .await;
    assert_problem(&expired, 403, "forbidden");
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
        .key("POST", "/v1/invitations", Some(invitation_body(&shared, "member")))
        .await;
    assert_eq!(control.status, 201, "{}", control.text);
    let other_pending = fx
        .session(&other.owner_token, "GET", "/v1/invitations", None)
        .await;
    assert_eq!(other_pending.json()["invitations"][0]["org_role"], "admin");
    assert_eq!(
        other_pending.json()["invitations"].as_array().unwrap().len(),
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
            fx.via(via, "POST", "/v1/invitations", Some(invitation_body(&address, "member"))),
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
            .via(via, "POST", "/v1/invitations", Some(invitation_body(&address, "member")))
            .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let id = created.json()["id"].as_str().unwrap().to_owned();
        let first = fx.last_token();
        let before = fx.invitations_state().await;

        // A replacement and a resend that fail leave the invitation as it was.
        fx.mail.fail_all(true);
        let replaced = fx
            .via(via, "POST", "/v1/invitations", Some(invitation_body(&address, "member")))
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
        let (response, ()) = tokio::join!(
            fx.via(via, "POST", &resend_uri, None),
            async {
                held.held().await;
                assert!(fx.accepts(&first).await);
                fx.is_dead(&fx.last_token()).await;
                held.fail();
            }
        );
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
                    .via(via, "POST", "/v1/invitations", Some(invitation_body(&held_address, "member")))
                    .await;
                assert_eq!(created.status, 201, "{}", created.text);
                format!("/v1/invitations/{}/resend", created.json()["id"].as_str().unwrap())
            } else {
                "/v1/invitations".to_owned()
            };
            let held_body = (!resend).then(|| invitation_body(&held_address, "member"));
            let mut held = fx.mail.hold_next();
            let (held_response, ()) = tokio::join!(
                fx.via(via, "POST", &held_uri, held_body),
                async {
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
                        .via(via, "POST", "/v1/invitations", Some(invitation_body(&other, "member")))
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
                }
            );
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
    let email = Some(mail.clone() as Arc<dyn EmailSender>);
    let app = if repeatable_read {
        AuthApp::with_repeatable_read(email).await
    } else {
        AuthApp::with_email(email.unwrap()).await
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
            fx.key("POST", "/v1/invitations", Some(invitation_body(&address, "member"))),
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
            fx.key("POST", "/v1/invitations", Some(invitation_body(&address, "member"))),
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
            fx.key("POST", "/v1/invitations", Some(invitation_body(&address, "member"))),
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
            fx.key("POST", "/v1/invitations", Some(invitation_body(&address, "member"))),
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
        .key("POST", "/v1/invitations", Some(invitation_body(&address, "member")))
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
            .via(via, "POST", "/v1/invitations", Some(invitation_body(&address, "member")))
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
        let keys: std::collections::BTreeSet<_> =
            mails.iter().map(|mail| mail.idempotency_key.clone()).collect();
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
    let member = fx.member("resetting").await;
    let _ = member;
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
    use ats_core::auth::OrgRole;
    for loss in ["revoke-key", "demote", "deactivate", "sign-out"] {
        for kind in ["member", "admin"] {
            if loss == "revoke-key" && kind == "admin" {
                continue;
            }
            let fx = Fx::new(&format!("keys-loss-{loss}-{kind}")).await;
            let via = if loss == "revoke-key" { Via::Key } else { Via::Admin };
            let address = fx.address("lost");
            let mut held = fx.mail.hold_next();
            let expected = if loss == "demote" { 403 } else { 401 };
            let (response, ()) = tokio::join!(
                fx.via(via, "POST", "/v1/invitations", Some(invitation_body(&address, kind))),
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
                        _ => fx.session(&fx.admin_token, "DELETE", "/v1/auth/sessions/current", None).await,
                    };
                    assert!(lost.status == 200 || lost.status == 204, "{}", lost.text);
                    held.deliver();
                }
            );
            let slug = if expected == 401 { "unauthenticated" } else { "forbidden" };
            assert_problem(&response, expected, slug);
            assert!(fx.pending_for(&address).await.is_empty());
            // The email was delivered, and its link never works.
            assert_eq!(fx.mail.received().len(), 1);
            fx.is_dead(&fx.last_token()).await;
            assert!(event_lines(&fx, "team.invitation.sent").is_empty());
            if loss == "revoke-key" {
                // A key revoked in flight is never recorded as used.
                assert_eq!(fx.last_used().await, None);
            }
            let _ = OrgRole::Member;
        }
    }

    // Control: the same request with the key still valid succeeds and records the use once.
    let fx = Fx::new("keys-loss-control").await;
    assert_eq!(fx.last_used().await, None);
    let created = fx
        .key("POST", "/v1/invitations", Some(invitation_body(&fx.address("ok"), "member")))
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    assert!(fx.last_used().await.is_some());
}

#[tokio::test]
async fn a_user_write_waiting_for_the_lock_decides_on_the_committed_state() {
    use ats_core::auth::sessions;
    let fx = Fx::new("keys-locked-writes").await;
    let now = common::start_time();

    // (a) A promotion in flight: every key write on the promoted user is forbidden afterwards,
    // and so is a `member` invitation that a privileged one overtook (item 6 (c)).
    for write in ["rename", "role-member", "memberships", "deactivate", "reactivate"] {
        let target = fx.member(&format!("promoted-{write}")).await;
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
        let (mut tx, pid) = fx.hold_organization().await;
        let uri = format!("/v1/users/{target}");
        let request = async {
            match write {
                "rename" => fx.key("PATCH", &uri, Some(json!({ "display_name": "X" }))).await,
                "role-member" => fx.key("PATCH", &uri, Some(json!({ "org_role": "member" }))).await,
                "memberships" => fx.key("PUT", &format!("{uri}/memberships"), Some(json!([]))).await,
                "deactivate" => fx.key("POST", &format!("{uri}/deactivate"), None).await,
                _ => fx.key("POST", &format!("{uri}/reactivate"), None).await,
            }
        };
        let (response, ()) = tokio::join!(request, async {
            testing::until_someone_waits_on(&fx.app.pool, pid).await;
            repo::users::update(&mut tx, target, "Promoted", OrgRole::Admin)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        });
        assert_problem(&response, 403, "forbidden");
        let rows = fx
            .rows(&format!(
                "SELECT concat_ws('|', org_role, display_name, status) FROM users
                 WHERE organization_id = $1 AND id = '{target}'"
            ))
            .await;
        let expected = if write == "reactivate" {
            "admin|Promoted|deactivated"
        } else {
            "admin|Promoted|active"
        };
        assert_eq!(rows, vec![expected.to_owned()], "{write}");
    }
    // The promotion is committed first: the same answer.
    let target = fx.member("promoted-before").await;
    {
        let mut tx = testing::tenant_tx(&fx.app.pool, fx.org.id).await;
        repo::organizations::lock(&mut tx).await.unwrap();
        repo::users::update(&mut tx, target, "Promoted", OrgRole::Admin)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let response = fx
        .key("PATCH", &format!("/v1/users/{target}"), Some(json!({ "display_name": "X" })))
        .await;
    assert_problem(&response, 403, "forbidden");

    // (c) A privileged invitation in flight for the address of a key's `member` invitation.
    for role in ["owner", "admin"] {
        let address = fx.address(&format!("privileged-{role}"));
        let (mut tx, pid) = fx.hold_organization().await;
        let before = fx.mail.received().len();
        let key_request = fx.key("POST", "/v1/invitations", Some(invitation_body(&address, "member")));
        let (response, ()) = tokio::join!(key_request, async {
            testing::until_someone_waits_on(&fx.app.pool, pid).await;
            let owner = ats_core::ids::InvitationId::new();
            let token = ats_core::auth::link_token::LinkToken::generate();
            repo::invitations::insert(
                &mut tx,
                &repo::invitations::NewInvitation {
                    id: owner,
                    email: &address,
                    org_role: if role == "owner" { OrgRole::Owner } else { OrgRole::Admin },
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
        assert_eq!(fx.mail.received().len(), before, "no email for the key's request");
        let pending = fx.pending_for(&address).await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["org_role"], role);
    }

    // (d) The caller's credential lost while the write waits: a revoked key and an ended
    // session both get `401`, and nothing changes.
    let writes: [(&str, String, Option<Value>); 4] = {
        let target = fx.member("lost-credential").await;
        let uri = format!("/v1/users/{target}");
        [
            ("PATCH", uri.clone(), Some(json!({ "display_name": "X" }))),
            ("PUT", format!("{uri}/memberships"), Some(json!([]))),
            ("POST", format!("{uri}/deactivate"), None),
            ("POST", format!("{uri}/reactivate"), None),
        ]
    };
    for (method, uri, body) in writes {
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
                .unwrap();
            let (key_id, key) = create_key(&fx.app, &fx.org.owner_token, json!({ "role": "admin" })).await;
            let before = fx.snapshot().await;
            let (mut tx, pid) = fx.hold_organization().await;
            let request = async {
                if credential == "key" {
                    key_request(&fx.app, &key, method, &uri, body.clone()).await
                } else {
                    fx.session(token.cookie_value(), method, &uri, body.clone()).await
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
                    repo::sessions::revoke(&mut tx, principal.session_id, now)
                        .await
                        .unwrap();
                }
                tx.commit().await.unwrap();
            });
            assert_problem(&response, 401, "unauthenticated");
            // The only change is the revoked credential itself.
            let after = fx.snapshot().await;
            if credential == "key" {
                assert_eq!(after, before, "{method} {uri}");
            } else {
                let strip = |snapshot: &str| snapshot.lines().take(3).collect::<Vec<_>>().join("\n");
                assert_eq!(strip(&after), strip(&before), "{method} {uri}");
            }
        }
    }
}
