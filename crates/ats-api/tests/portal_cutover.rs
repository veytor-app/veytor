//! ATS-002 S3 follow-up (talvoro-3eol): rehearse the portal credential cutover
//! (`20261219000000_portal_credential_email.sql`) with the deployed database role split of
//! `docs/deployment/database.md`.
//!
//! The test creates its own owner role and API role, each with a unique name, both
//! `LOGIN NOSUPERUSER NOBYPASSRLS`, and drops them at the end, also when it fails. It then does
//! what the deployment guide says, in order:
//!
//! 1. the old release's schema is migrated as the owner role, with its original grants, and the
//!    old release writes a portal link and a portal session as the API role;
//! 2. the new release's `ats-api migrate` runs as the owner role, then the documented
//!    post-upgrade grants run as the owner role;
//! 3. the new API starts as the API role with `VEYTOR_MIGRATE_ON_START=false`;
//! 4. over HTTP: the legacy link and session fail, a fresh link signs in, and a staff correction
//!    of the candidate's email revokes the new link and session.

mod common;

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::process::Command;
use std::str::FromStr;
use std::sync::Arc;

use ats_api::app::{ApiConfig, PreparedApi};
use ats_core::auth::bootstrap::{BootstrapInput, bootstrap};
use ats_core::auth::link_token::LinkToken;
use ats_core::auth::password::Argon2Passwords;
use ats_core::auth::sessions::SessionToken;
use ats_core::config::DatabaseSettings;
use ats_core::db;
use ats_core::secret::Secret;
use ats_core::testing::mailpit::Mailpit;
use ats_core::testing::{self, TestDatabase};
use common::portal::{open_path, portal_call, portal_request, redeem};
use common::team::{MAIL_WAIT, assert_problem, link_token};
use common::{ORIGIN, TestResponse};
use serde_json::{Value, json};
use sqlx::migrate::Migrator;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, Executor, PgConnection, PgPool};

/// The first migration of the new release: the portal credentials gain their email binding.
const CUTOVER_VERSION: i64 = 20261219000000;

/// The role names the deployment guide uses; the test substitutes its own unique names.
const DOCUMENTED_OWNER: &str = "talvoro_owner";
const DOCUMENTED_API: &str = "talvoro_api";

const DEPLOYMENT_GUIDE: &str = include_str!("../../../docs/deployment/database.md");

/// The post-migration grants for the schema before the credential cutover.
const LEGACY_POST_MIGRATION: &str = r#"
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO talvoro_api;
REVOKE UPDATE, DELETE, TRUNCATE ON privacy_consents, audit_logs, ai_scoring_audit_logs FROM talvoro_api;
GRANT SELECT, INSERT ON privacy_consents, audit_logs, ai_scoring_audit_logs TO talvoro_api;
"#;

/// Drops the roles the test created. Declared before the test database, so it runs after the
/// database that uses the roles is dropped, also when the test panics.
struct RoleGuard {
    admin: PgConnectOptions,
    roles: Vec<String>,
}

impl Drop for RoleGuard {
    fn drop(&mut self) {
        let admin = self.admin.clone();
        let roles = std::mem::take(&mut self.roles);
        let dropped = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build a runtime to drop the test roles");
            runtime.block_on(async move {
                let mut conn = PgConnection::connect_with(&admin).await?;
                for role in roles {
                    conn.execute(format!(r#"DROP ROLE IF EXISTS "{role}""#).as_str())
                        .await?;
                }
                conn.close().await
            })
        })
        .join();
        if !std::thread::panicking() {
            dropped.expect("drop thread").expect("drop the test roles");
        }
    }
}

/// The server the tests use, with the credentials of the test role (`CREATEROLE`, `CREATEDB`).
fn admin_options() -> PgConnectOptions {
    let url = std::env::var("TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("set TEST_DATABASE_URL (or DATABASE_URL) to a PostgreSQL 17 server");
    PgConnectOptions::from_str(&url).expect("a valid PostgreSQL URL")
}

/// A role of this run: its name and the connection options that log in as it.
struct Login {
    role: String,
    password: String,
}

impl Login {
    fn new(kind: &str, suffix: &str) -> Self {
        Self {
            role: format!("cutover_{kind}_{suffix}"),
            password: uuid::Uuid::new_v4().simple().to_string(),
        }
    }

    fn options(&self, test_db: &TestDatabase) -> PgConnectOptions {
        test_db
            .connect_options()
            .username(&self.role)
            .password(&self.password)
    }

    fn settings(&self, test_db: &TestDatabase) -> DatabaseSettings {
        DatabaseSettings::new(self.options(test_db))
    }

    /// A `postgres://` URL that logs in as this role, for the `ats-api` child process.
    fn url(&self, test_db: &TestDatabase) -> String {
        let url = test_db.url();
        let (scheme, rest) = url.split_once("://").expect("a URL");
        let (_, after_credentials) = rest.split_once('@').expect("credentials in the URL");
        format!(
            "{scheme}://{}:{}@{after_credentials}",
            self.role, self.password
        )
    }
}

/// The ```sql block of the deployment guide that contains `marker`. There must be exactly one.
fn documented_sql(marker: &str) -> String {
    let mut blocks = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in DEPLOYMENT_GUIDE.lines() {
        match (&mut current, line.trim_end()) {
            (None, "```sql") => current = Some(Vec::new()),
            (Some(lines), "```") => {
                blocks.push(lines.join("\n"));
                current = None;
            }
            (Some(lines), _) => lines.push(line),
            (None, _) => {}
        }
    }
    let matching: Vec<String> = blocks
        .into_iter()
        .filter(|block| block.contains(marker))
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "exactly one documented SQL block contains {marker:?}"
    );
    matching.into_iter().next().unwrap()
}

/// Applies the deployment grants as the owner, replacing the example role names.
async fn apply_grants(conn: &mut PgConnection, sql: &str, owner: &str, api: &str) {
    let sql = sql
        .replace(DOCUMENTED_OWNER, &format!(r#""{owner}""#))
        .replace(DOCUMENTED_API, &format!(r#""{api}""#));
    sqlx::raw_sql(&sql)
        .execute(conn)
        .await
        .unwrap_or_else(|err| panic!("the documented statements fail: {err}\n{sql}"));
}

/// The old release's schema: every migration before the cutover.
fn previous_release() -> Migrator {
    Migrator {
        migrations: Cow::Owned(
            db::MIGRATOR
                .iter()
                .filter(|migration| migration.version < CUTOVER_VERSION)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
}

/// What the old release left in the database before the cutover.
struct Legacy {
    link: LinkToken,
    session: SessionToken,
}

/// Writes, as the old release would, an unexpired link and session without the email binding for
/// the candidate, then corrects the candidate's address, which the old release left unchecked.
async fn legacy_writer(
    pool: &PgPool,
    org: ats_core::ids::OrganizationId,
    unit: ats_core::ids::BusinessUnitId,
    candidate: ats_core::ids::CandidateId,
    corrected_email: &str,
) -> Legacy {
    let link = LinkToken::generate();
    let session = SessionToken::generate();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL talvoro.system_access = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO portal_links (id, organization_id, business_unit_id, candidate_id,
             token_sha256, message_id, created_at, expires_at)
         VALUES (gen_random_uuid(), $1, $2, $3, $4, 'legacy-link@example.com',
             now() - interval '1 minute', now() + interval '1 hour')",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(&link.hash()[..])
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO portal_sessions (id, organization_id, business_unit_id, candidate_id,
             token_sha256, evidence_message_id, created_at, last_seen_at, idle_expires_at,
             absolute_expires_at)
         VALUES (gen_random_uuid(), $1, $2, $3, $4, 'legacy-session@example.com',
             now() - interval '1 minute', now() - interval '1 minute',
             now() + interval '30 minutes', now() + interval '2 hours')",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(&session.hash()[..])
    .execute(&mut *tx)
    .await
    .unwrap();
    let correction = sqlx::query(
        "UPDATE candidates SET email = $4
         WHERE organization_id = $1 AND business_unit_id = $2 AND id = $3",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(corrected_email)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(correction.rows_affected(), 1);
    tx.commit().await.unwrap();
    Legacy { link, session }
}

fn unique_email(prefix: &str) -> String {
    format!("{prefix}-{}@example.com", uuid::Uuid::new_v4().simple())
}

/// A distinct client address per request, so the per-IP limit never answers instead.
fn next_peer() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    format!("203.0.{}.{}", (n >> 8) & 255, n & 255)
}

/// The `Message-ID`s the database stores on portal links, as the owner sees them.
async fn link_message_ids(pool: &PgPool) -> BTreeSet<String> {
    testing::snapshot(pool, "portal_links")
        .await
        .iter()
        .filter_map(|row| {
            let row: Value = serde_json::from_str(row).unwrap();
            row["message_id"].as_str().map(str::to_owned)
        })
        .collect()
}

/// `POST /v1/portal/links` for `email`, then the token of the email that arrives in Mailpit,
/// found by the `Message-ID` the link row stores.
async fn request_link_token(
    router: &axum::Router,
    owner_pool: &PgPool,
    mailpit: &Mailpit,
    slug: &str,
    email: &str,
) -> String {
    let known = link_message_ids(owner_pool).await;
    let body = json!({ "organization_slug": slug, "email": email });
    let response = common::send(
        router,
        portal_request("POST", "/v1/portal/links", None, Some(&body), &next_peer()),
    )
    .await;
    assert_eq!(response.status, 202, "{}", response.text);
    // The API issues the link after it answers: wait for its row, as the Mailpit harness waits
    // for the message, on an interval bounded by a timeout.
    let new = tokio::time::timeout(MAIL_WAIT, async {
        let mut poll = tokio::time::interval(std::time::Duration::from_millis(25));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            poll.tick().await;
            let new: Vec<String> = link_message_ids(owner_pool)
                .await
                .difference(&known)
                .cloned()
                .collect();
            if !new.is_empty() {
                return new;
            }
        }
    })
    .await
    .expect("the API issued the link");
    assert_eq!(new.len(), 1, "one new link: {new:?}");
    let message = mailpit.find_by_message_id(&new[0], MAIL_WAIT).await;
    link_token(&message.text, &open_path(slug))
}

async fn portal_me(router: &axum::Router, cookie: &str) -> TestResponse {
    portal_call(router, "GET", "/v1/portal/me", cookie, None).await
}

#[tokio::test]
async fn the_cutover_with_the_deployed_role_split_revokes_legacy_credentials() {
    let suffix = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
    let owner = Login::new("owner", &suffix);
    let api = Login::new("api", &suffix);
    // Dropped last: after the test database, which the roles' pools and the API still use.
    let _roles = RoleGuard {
        admin: admin_options(),
        roles: vec![api.role.clone(), owner.role.clone()],
    };
    let test_db = TestDatabase::create().await;

    // The operator's step: the two login roles, and the database owned by the owner role.
    let mut admin = PgConnection::connect_with(&test_db.connect_options())
        .await
        .expect("connect as the test role");
    for login in [&owner, &api] {
        let role = &login.role;
        let password = &login.password;
        admin
            .execute(
                format!(
                    r#"CREATE ROLE "{role}" LOGIN PASSWORD '{password}' NOSUPERUSER NOBYPASSRLS"#
                )
                .as_str(),
            )
            .await
            .expect("the test role has CREATEROLE");
        // The test role made this role: it may use it, so it can hand the database over and
        // drop the database again.
        admin
            .execute(
                format!(r#"GRANT "{role}" TO CURRENT_USER WITH INHERIT TRUE, SET TRUE"#).as_str(),
            )
            .await
            .expect("grant a role the test created to the test role");
    }
    let database = test_db.name();
    admin
        .execute(format!(r#"ALTER DATABASE "{database}" OWNER TO "{}""#, owner.role).as_str())
        .await
        .expect("hand the database to the owner role");
    admin.close().await.unwrap();

    // The documented statements, as the owner role.
    let default_privileges = documented_sql("ALTER DEFAULT PRIVILEGES FOR ROLE talvoro_owner");
    let post_migration = documented_sql("ON ALL TABLES IN SCHEMA public TO");
    let mut owner_conn = PgConnection::connect_with(&owner.options(&test_db))
        .await
        .expect("connect as the owner role");
    apply_grants(&mut owner_conn, &default_privileges, &owner.role, &api.role).await;

    // The old release: migrated as the owner, the grants applied, then it writes as the API role.
    let owner_pool = db::connect(&owner.settings(&test_db)).await.unwrap();
    previous_release().run(&owner_pool).await.unwrap();
    apply_grants(
        &mut owner_conn,
        LEGACY_POST_MIGRATION,
        &owner.role,
        &api.role,
    )
    .await;
    let slug = format!("cutover-{suffix}");
    let created = bootstrap(
        &owner_pool,
        Arc::new(Argon2Passwords::new()),
        BootstrapInput {
            org_slug: slug.clone(),
            org_name: "Cutover Inc.".to_owned(),
            country: "BR".to_owned(),
            owner_email: unique_email("owner"),
            owner_name: "Owner Name".to_owned(),
            password: Secret::new("owner password long".to_owned()),
        },
        jiff::Timestamp::now(),
    )
    .await
    .expect("bootstrap");
    let original = unique_email("ana");
    let current = unique_email("ana-current");
    let candidate = testing::insert_candidate(
        &owner_pool,
        created.organization_id,
        created.business_unit_id,
        created.owner_id,
        "Ana Example",
        &original,
        jiff::Timestamp::now(),
    )
    .await;
    let old_api = db::connect(&api.settings(&test_db)).await.unwrap();
    let legacy = legacy_writer(
        &old_api,
        created.organization_id,
        created.business_unit_id,
        candidate,
        &current,
    )
    .await;
    old_api.close().await;

    // The cutover: the new release's `ats-api migrate` as the owner, then the post-upgrade grants.
    let migrated = Command::new(env!("CARGO_BIN_EXE_ats-api"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("DATABASE_URL", owner.url(&test_db))
        .arg("migrate")
        .output()
        .expect("run ats-api migrate");
    assert!(
        migrated.status.success(),
        "ats-api migrate as the owner role: {}",
        String::from_utf8_lossy(&migrated.stderr)
    );
    apply_grants(&mut owner_conn, &post_migration, &owner.role, &api.role).await;
    assert_eq!(
        db::latest_applied_version(&owner_pool).await.unwrap(),
        Some(db::latest_embedded_version())
    );

    // The new API, as the API role, with startup migrations disabled.
    let mut config = ApiConfig::from_lookup(|name| match name {
        "DATABASE_URL" => Some(api.url(&test_db)),
        "IDENTITY_DIGEST_KEY" => Some(testing::TEST_IDENTITY_DIGEST_KEY.to_owned()),
        "PIPELINE_CURSOR_KEY" => Some(ats_core::testing::TEST_PIPELINE_CURSOR_KEY.to_owned()),
        "VEYTOR_MIGRATE_ON_START" => Some("false".to_owned()),
        "PUBLIC_ORIGIN" => Some(ORIGIN.to_owned()),
        "EMAIL_BACKEND" => Some("smtp".to_owned()),
        "EMAIL_FROM" => Some("Veytor <no-reply@veytor.test>".to_owned()),
        "SMTP_HOST" => Some("127.0.0.1".to_owned()),
        "SMTP_PORT" => std::env::var("MAILPIT_SMTP_PORT").ok(),
        "SMTP_TLS" => Some("none".to_owned()),
        _ => None,
    })
    .expect("config");
    config.database = api.settings(&test_db);
    assert!(!config.migrate_on_start);
    let api_pool = db::connect(&config.database).await.unwrap();
    let (role_is_plain,): (bool,) = sqlx::query_as(
        "SELECT NOT rolsuper AND NOT rolbypassrls AND NOT rolcreaterole AND NOT rolcreatedb
         FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(&api_pool)
    .await
    .unwrap();
    assert!(role_is_plain, "the API role holds no privileged attribute");
    api_pool.close().await;
    let prepared = PreparedApi::prepare(&config)
        .await
        .expect("the API starts as the API role on the migrated database");
    let router = prepared.router();
    let mailpit = Mailpit::from_env();

    // 1. The credentials the old release wrote fail.
    let cookie = legacy.session.cookie_value().to_owned();
    let me = portal_me(&router, &cookie).await;
    assert_problem(&me, 401, "unauthenticated");
    let refused = redeem(&router, legacy.link.expose()).await;
    assert_problem(&refused, 400, "invalid-token");

    // 2. A fresh link signs in, for the candidate's current address.
    let signed_in_token = request_link_token(&router, &owner_pool, &mailpit, &slug, &current).await;
    let opened = redeem(&router, &signed_in_token).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    assert_eq!(opened.json()["candidate"]["email"], current.as_str());
    let session = opened.portal_cookie();
    let me = portal_me(&router, &session).await;
    assert_eq!(me.status, 200, "{}", me.text);
    // A second link stays unused.
    let unused = request_link_token(&router, &owner_pool, &mailpit, &slug, &current).await;

    // 3. Staff correct the candidate's email: the new link and session are revoked.
    let staff = testing::insert_session(
        &owner_pool,
        created.organization_id,
        created.owner_id,
        jiff::Timestamp::now(),
    )
    .await;
    let corrected = unique_email("ana-corrected");
    let path = format!(
        "/v1/business-units/{}/candidates/{candidate}",
        created.business_unit_id
    );
    let changed = common::call(
        &router,
        "PATCH",
        &path,
        staff.cookie_value(),
        Some(json!({ "email": corrected })),
    )
    .await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    let me = portal_me(&router, &session).await;
    assert_problem(&me, 401, "unauthenticated");
    let refused = redeem(&router, &unused).await;
    assert_problem(&refused, 400, "invalid-token");

    // The correction also sends the pending privacy notice with its own portal link. Wait
    // for that delivery before taking the baseline for the separate sign-in request.
    tokio::time::timeout(MAIL_WAIT, async {
        let mut poll = tokio::time::interval(std::time::Duration::from_millis(25));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            poll.tick().await;
            let detail = common::call(&router, "GET", &path, staff.cookie_value(), None).await;
            assert_eq!(detail.status, 200, "{}", detail.text);
            if detail.json()["privacy_notice"]["status"] == "sent" {
                break;
            }
        }
    })
    .await
    .expect("the corrected address received its privacy notice");

    // A link for the corrected address works.
    let fresh = request_link_token(&router, &owner_pool, &mailpit, &slug, &corrected).await;
    let reopened = redeem(&router, &fresh).await;
    assert_eq!(reopened.status, 200, "{}", reopened.text);
    assert_eq!(reopened.json()["candidate"]["email"], corrected.as_str());
    let me = portal_me(&router, &reopened.portal_cookie()).await;
    assert_eq!(me.status, 200, "{}", me.text);

    drop(router);
    drop(prepared);

    // 4. The server and its job workers, which connect as the same role, start too.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    PreparedApi::prepare(&config)
        .await
        .expect("the API prepares again")
        .serve(listener, std::future::ready(()))
        .await
        .expect("the server and its workers start as the API role");
    owner_conn.close().await.unwrap();
    owner_pool.close().await;
}
