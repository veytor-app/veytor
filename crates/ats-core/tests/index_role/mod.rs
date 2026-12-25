//! The index role of ADR 0012 section 2, as the deployment guide creates it. Roles belong to the
//! whole cluster, so each test makes one under a name of its own.

use ats_core::testing::TestDatabase;
use sqlx::PgPool;
use sqlx::postgres::PgConnectOptions;
use uuid::Uuid;

/// A login role of one test alone, a member of nothing, which the current role administers.
pub struct IndexRole {
    pub name: String,
    password: String,
}

impl IndexRole {
    pub async fn create(pool: &PgPool) -> Self {
        let role = Self {
            name: format!("talent_index_{}", Uuid::new_v4().simple()),
            password: Uuid::new_v4().simple().to_string(),
        };
        let Self { name, password } = &role;
        sqlx::raw_sql(&format!(
            r#"CREATE ROLE "{name}" LOGIN PASSWORD '{password}' NOSUPERUSER NOBYPASSRLS;
               GRANT "{name}" TO current_user WITH INHERIT TRUE, SET TRUE"#
        ))
        .execute(pool)
        .await
        .unwrap();
        role
    }

    /// How this role logs in to `database`.
    pub fn options(&self, database: &TestDatabase) -> PgConnectOptions {
        let settings = database.settings();
        let options = settings.connect_options.expose().clone();
        options.username(&self.name).password(&self.password)
    }

    /// Runs the deployment guide's adoption statements for this role.
    pub async fn adopt(&self, pool: &PgPool) {
        let document = include_str!("../../../../docs/deployment/database.md");
        let (_, rest) = document
            .split_once("<!-- talent-index-adoption -->\n\n```sql\n")
            .expect("the adoption statements");
        let (statements, _) = rest.split_once("```").unwrap();
        sqlx::raw_sql(
            &statements
                .replace("talvoro_index", &self.name)
                .replace("talvoro_owner", "current_user"),
        )
        .execute(pool)
        .await
        .unwrap();
    }

    pub async fn drop(self, pool: &PgPool) {
        let name = &self.name;
        sqlx::raw_sql(&format!(
            r#"REASSIGN OWNED BY "{name}" TO current_user; DROP OWNED BY "{name}";
               DROP ROLE "{name}""#
        ))
        .execute(pool)
        .await
        .unwrap();
    }
}
