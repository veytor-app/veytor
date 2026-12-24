//! The two database roles of `docs/deployment/database.md`, for tests that run the release as
//! a deployment does.

use std::str::FromStr;

use ats_core::config::DatabaseSettings;
use ats_core::testing::TestDatabase;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, Executor, PgConnection};

/// The role names the deployment guide uses; the test substitutes its own unique names.
pub const DOCUMENTED_OWNER: &str = "talvoro_owner";
pub const DOCUMENTED_API: &str = "talvoro_api";

const DEPLOYMENT_GUIDE: &str = include_str!("../../../../docs/deployment/database.md");

/// Drops the roles the test created. Declared before the test database, so it runs after the
/// database that uses the roles is dropped, also when the test panics.
pub struct RoleGuard {
    pub admin: PgConnectOptions,
    pub roles: Vec<String>,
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
pub fn admin_options() -> PgConnectOptions {
    let url = std::env::var("TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("set TEST_DATABASE_URL (or DATABASE_URL) to a PostgreSQL 17 server");
    PgConnectOptions::from_str(&url).expect("a valid PostgreSQL URL")
}

/// A role of this run: its name and the connection options that log in as it.
pub struct Login {
    pub role: String,
    pub password: String,
}

impl Login {
    pub fn new(kind: &str, suffix: &str) -> Self {
        Self {
            role: format!("{kind}_{suffix}"),
            password: uuid::Uuid::new_v4().simple().to_string(),
        }
    }

    pub fn options(&self, test_db: &TestDatabase) -> PgConnectOptions {
        test_db
            .connect_options()
            .username(&self.role)
            .password(&self.password)
    }

    pub fn settings(&self, test_db: &TestDatabase) -> DatabaseSettings {
        DatabaseSettings::new(self.options(test_db))
    }

    /// A `postgres://` URL that logs in as this role, for the `ats-api` child process.
    pub fn url(&self, test_db: &TestDatabase) -> String {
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
pub fn documented_sql(marker: &str) -> String {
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
pub async fn apply_grants(conn: &mut PgConnection, sql: &str, owner: &str, api: &str) {
    let sql = sql
        .replace(DOCUMENTED_OWNER, &format!(r#""{owner}""#))
        .replace(DOCUMENTED_API, &format!(r#""{api}""#));
    sqlx::raw_sql(&sql)
        .execute(conn)
        .await
        .unwrap_or_else(|err| panic!("the documented statements fail: {err}\n{sql}"));
}

/// The operator's step of the guide: the two login roles, and the database owned by the owner
/// role. The roles are unique to the run; drop the guard after the database.
pub async fn create_logins(test_db: &TestDatabase, owner: &Login, api: &Login) {
    let mut admin = PgConnection::connect_with(&test_db.connect_options())
        .await
        .expect("connect as the test role");
    for login in [owner, api] {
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
}
