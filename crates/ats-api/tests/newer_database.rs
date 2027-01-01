//! A database that a newer version has updated holds a migration this build does not embed. An
//! older build must refuse to start on it: it would ignore the rules newer columns carry.

mod common;

use std::process::Command;

use ats_api::app::{ApiConfig, PreparedApi, StartupError};
use ats_core::config::DatabaseSettings;
use ats_core::db::{self, DbError};
use ats_core::testing::{self, TestDatabase};
use common::roles::{Login, RoleGuard, admin_options, apply_grants, create_logins, documented_sql};
use sqlx::{Connection, PgConnection, PgPool};

/// Every table a start writes to before it serves, and the job queue's.
const WRITTEN_AT_START: [&str; 4] = [
    "consent_notice_minimums",
    "identity_key_check",
    "underway.task",
    "underway.task_schedule",
];

fn environment(url: &str, migrate_on_start: bool) -> [(&'static str, String); 8] {
    [
        ("DATABASE_URL", url.to_owned()),
        ("VEYTOR_MIGRATE_ON_START", migrate_on_start.to_string()),
        (
            "IDENTITY_DIGEST_KEY",
            testing::TEST_IDENTITY_DIGEST_KEY.to_owned(),
        ),
        (
            "PIPELINE_CURSOR_KEY",
            testing::TEST_PIPELINE_CURSOR_KEY.to_owned(),
        ),
        ("OFFER_LINK_KEY", testing::TEST_OFFER_LINK_KEY.to_owned()),
        (
            "SPAM_NETWORK_KEY",
            testing::TEST_SPAM_NETWORK_KEY.to_owned(),
        ),
        (
            "SCHEDULING_LINK_KEY",
            testing::TEST_SCHEDULING_LINK_KEY.to_owned(),
        ),
        (
            "TALENT_SEARCH_CURSOR_KEY",
            testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned(),
        ),
    ]
}

async fn prepare(
    settings: DatabaseSettings,
    migrate_on_start: bool,
) -> Result<PreparedApi, StartupError> {
    let env = environment("postgres://unused@localhost/unused", migrate_on_start);
    let mut config = ApiConfig::from_lookup(|name| {
        env.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone())
    })
    .expect("config");
    config.database = settings;
    PreparedApi::prepare(&config).await
}

/// Records `version` as applied, as the migration of a newer version would have.
async fn record_migration(pool: &PgPool, version: i64) {
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
         VALUES ($1, 'from a newer version', true, '\\x00'::bytea, 0)",
    )
    .bind(version)
    .execute(pool)
    .await
    .expect("record a migration");
}

async fn migrated(test_db: &TestDatabase) -> PgPool {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    pool
}

async fn row_counts(pool: &PgPool) -> Vec<i64> {
    let mut counts = Vec::new();
    for table in WRITTEN_AT_START {
        let sql = format!("SELECT count(*) FROM {table}");
        counts.push(
            sqlx::query_scalar(&sql)
                .fetch_one(pool)
                .await
                .expect("count"),
        );
    }
    counts
}

fn assert_refused(result: Result<PreparedApi, StartupError>, expected: i64) {
    let err = result.expect_err("must not start");
    assert!(
        matches!(
            err,
            StartupError::Database(DbError::NewerDatabase { version }) if version == expected
        ),
        "{err:?}"
    );
    assert_eq!(
        err.to_string(),
        format!(
            "the database has migration {expected}, which this version of Veytor does not know, \
             so a newer version has updated it; start that version, or restore the backup taken \
             before the update"
        )
    );
}

#[tokio::test]
async fn an_unknown_applied_migration_refuses_the_start_before_any_write() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let newer = db::latest_embedded_version() + 1;
    record_migration(&pool, newer).await;
    let before = row_counts(&pool).await;

    for migrate_on_start in [false, true] {
        assert_refused(prepare(test_db.settings(), migrate_on_start).await, newer);
        assert_eq!(row_counts(&pool).await, before, "{migrate_on_start}");
    }
    pool.close().await;
}

/// A newer version's migration can sort before ones this build embeds. The oldest is named.
#[tokio::test]
async fn an_unknown_migration_older_than_the_newest_embedded_one_is_refused() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let older = db::latest_embedded_version() - 1;
    assert!(db::embedded_versions().all(|version| version != older));
    record_migration(&pool, db::latest_embedded_version() + 1).await;
    record_migration(&pool, older).await;
    pool.close().await;

    for migrate_on_start in [false, true] {
        assert_refused(prepare(test_db.settings(), migrate_on_start).await, older);
    }
}

#[tokio::test]
async fn a_pending_migration_does_not_refuse_a_start_that_does_not_migrate() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = $1")
        .bind(db::latest_embedded_version())
        .execute(&pool)
        .await
        .expect("forget the newest migration");
    pool.close().await;

    prepare(test_db.settings(), false)
        .await
        .expect("prepare as before; /readyz reports the pending migration");
}

/// The role of `docs/deployment/database.md` cannot create in `public`, so the check has to run
/// before the migration runner touches its ledger.
#[tokio::test]
async fn the_api_role_is_told_which_migration_it_does_not_know() {
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let owner = Login::new("owner", &suffix);
    let api = Login::new("api", &suffix);
    let _roles = RoleGuard {
        admin: admin_options(),
        roles: vec![api.role.clone(), owner.role.clone()],
    };
    let test_db = TestDatabase::create().await;
    create_logins(&test_db, &owner, &api).await;
    let mut owner_conn = PgConnection::connect_with(&owner.options(&test_db))
        .await
        .expect("connect as the owner");
    let default_privileges = documented_sql("ALTER DEFAULT PRIVILEGES FOR ROLE talvoro_owner");
    apply_grants(&mut owner_conn, &default_privileges, &owner.role, &api.role).await;
    let owner_pool = db::connect(&owner.settings(&test_db))
        .await
        .expect("connect");
    db::migrate(&owner_pool)
        .await
        .expect("migrate as the owner");
    for marker in [
        "ON ALL TABLES IN SCHEMA public TO",
        "GRANT USAGE ON SCHEMA underway TO",
    ] {
        apply_grants(
            &mut owner_conn,
            &documented_sql(marker),
            &owner.role,
            &api.role,
        )
        .await;
    }
    let newer = db::latest_embedded_version() + 1;
    record_migration(&owner_pool, newer).await;
    owner_pool.close().await;

    for migrate_on_start in [false, true] {
        assert_refused(
            prepare(api.settings(&test_db), migrate_on_start).await,
            newer,
        );
    }
}

#[tokio::test]
async fn the_binary_names_the_unknown_migration_and_never_listens() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let newer = db::latest_embedded_version() + 1;
    record_migration(&pool, newer).await;
    pool.close().await;

    for migrate_on_start in [false, true] {
        // Reserve a port, release it, and make sure the API never binds it.
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = probe.local_addr().expect("addr").to_string();
        drop(probe);

        let output = Command::new(env!("CARGO_BIN_EXE_ats-api"))
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .envs(environment(&test_db.url(), migrate_on_start))
            .env("VEYTOR_LISTEN_ADDR", &addr)
            .output()
            .expect("run ats-api");

        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!("the database has migration {newer}")),
            "{stderr}"
        );
        assert!(
            std::net::TcpStream::connect(&addr).is_err(),
            "the API never listened"
        );
    }
}
