//! Who may write `consent_notice_minimums`, on an installation set up with the statements of
//! `docs/deployment/database.md`, plus a read-only reporting role of the consent ledger.

mod common;

use std::process::Command;

use ats_core::privacy::notice_minimums::install_country_pack_minimums;
use ats_core::testing::TestDatabase;
use common::roles::{Login, RoleGuard, admin_options, apply_grants, create_logins, documented_sql};
use sqlx::{Connection, Executor, PgConnection};

#[tokio::test]
async fn only_a_role_that_writes_the_ledger_writes_the_minimums_and_none_deletes_them() {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let owner = Login::new("owner", &suffix);
    let api = Login::new("api", &suffix);
    let reader = Login::new("reader", &suffix);
    let _roles = RoleGuard {
        admin: admin_options(),
        roles: vec![reader.role.clone(), api.role.clone(), owner.role.clone()],
    };
    let test_db = TestDatabase::create().await;
    create_logins(&test_db, &owner, &api).await;
    let mut admin = PgConnection::connect_with(&test_db.connect_options())
        .await
        .expect("connect as the test role");
    admin
        .execute(
            format!(
                r#"CREATE ROLE "{}" LOGIN PASSWORD '{}' NOSUPERUSER NOBYPASSRLS"#,
                reader.role, reader.password
            )
            .as_str(),
        )
        .await
        .expect("create the reporting role");
    admin.close().await.unwrap();

    let mut owner_conn = PgConnection::connect_with(&owner.options(&test_db))
        .await
        .expect("connect as the owner");
    let default_privileges = documented_sql("ALTER DEFAULT PRIVILEGES FOR ROLE talvoro_owner");
    apply_grants(&mut owner_conn, &default_privileges, &owner.role, &api.role).await;
    owner_conn
        .execute(
            format!(
                r#"ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO "{}""#,
                reader.role
            )
            .as_str(),
        )
        .await
        .expect("the reporting role reads every table");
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

    assert_privileges(&mut owner_conn, &reader.role, &["SELECT"]).await;

    // Twice: an upgrade runs them again.
    let public = documented_sql("ON ALL TABLES IN SCHEMA public TO");
    for _ in 0..2 {
        apply_grants(&mut owner_conn, &public, &owner.role, &api.role).await;
        assert_privileges(&mut owner_conn, &api.role, &["SELECT", "INSERT", "UPDATE"]).await;
    }
    assert_privileges(&mut owner_conn, &reader.role, &["SELECT"]).await;

    let pool = ats_core::db::connect(&api.settings(&test_db))
        .await
        .expect("connect as the serving role");
    install_country_pack_minimums(&pool)
        .await
        .expect("the serving role runs the startup upsert");
    pool.close().await;
}

async fn assert_privileges(conn: &mut PgConnection, role: &str, held: &[&str]) {
    for privilege in ["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"] {
        let has: bool = sqlx::query_scalar(
            "SELECT has_table_privilege($1::name, 'consent_notice_minimums', $2)",
        )
        .bind(role)
        .bind(privilege)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        assert_eq!(has, held.contains(&privilege), "{role}: {privilege}");
    }
}
