//! Database pool and migration runner against a real PostgreSQL 17 server.
//!
//! Every test gets its own empty database from `TEST_DATABASE_URL` (or `DATABASE_URL`).

use std::time::Duration;

use ats_core::config::{ConfigError, DatabaseSettings};
use ats_core::db::{self, DbError};
use ats_core::testing::TestDatabase;

async fn applied_versions(pool: &sqlx::PgPool) -> Vec<(i64, i64)> {
    sqlx::query_as(
        "SELECT version, count(*) FROM _sqlx_migrations GROUP BY version ORDER BY version",
    )
    .fetch_all(pool)
    .await
    .expect("list applied migrations")
}

/// Versions of the job queue's own migrations, with how often each was applied.
async fn queue_versions(pool: &sqlx::PgPool) -> Vec<(i64, i64)> {
    sqlx::query_as(
        "SELECT version, count(*) FROM underway._sqlx_migrations WHERE success \
         GROUP BY version ORDER BY version",
    )
    .fetch_all(pool)
    .await
    .expect("list applied queue migrations")
}

/// Underway 0.2 ships six migrations (`vendor/underway/migrations`).
const QUEUE_MIGRATIONS: usize = 6;

#[tokio::test]
async fn migrate_applies_every_migration_and_enables_vector() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");

    let report = db::migrate(&pool).await.expect("migrate");

    let embedded: Vec<i64> = db::embedded_versions().collect();
    assert!(!embedded.is_empty());
    assert_eq!(
        report.applied, embedded,
        "a fresh database applies every migration"
    );
    assert_eq!(
        applied_versions(&pool).await,
        embedded.iter().map(|v| (*v, 1)).collect::<Vec<_>>()
    );
    let vector: Option<String> =
        sqlx::query_scalar("SELECT extversion FROM pg_extension WHERE extname = 'vector'")
            .fetch_optional(&pool)
            .await
            .expect("query pg_extension");
    assert!(
        vector.is_some(),
        "the vector extension exists after migrating"
    );
    let queue = queue_versions(&pool).await;
    assert_eq!(
        queue.len(),
        QUEUE_MIGRATIONS,
        "every queue migration is applied"
    );
    assert!(queue.iter().all(|(_, n)| *n == 1));
    let ours_first: bool = sqlx::query_scalar(
        "SELECT (SELECT max(installed_on) FROM public._sqlx_migrations) \
             <= (SELECT min(installed_on) FROM underway._sqlx_migrations)",
    )
    .fetch_one(&pool)
    .await
    .expect("compare migration times");
    assert!(ours_first, "our migrations run before the queue migrations");
    assert_eq!(
        db::latest_applied_version(&pool).await.expect("latest"),
        Some(db::latest_embedded_version())
    );

    let again = db::migrate(&pool).await.expect("second migrate");
    assert!(
        again.applied.is_empty(),
        "a migrated database has nothing to apply"
    );
    pool.close().await;
}

#[tokio::test]
async fn concurrent_runners_both_succeed_and_apply_each_migration_once() {
    let test_db = TestDatabase::create().await;
    let first = db::connect(&test_db.settings())
        .await
        .expect("connect first");
    let second = db::connect(&test_db.settings())
        .await
        .expect("connect second");

    let (a, b) = tokio::join!(db::migrate(&first), db::migrate(&second));
    let (a, b) = (a.expect("first runner"), b.expect("second runner"));

    let embedded: Vec<i64> = db::embedded_versions().collect();
    let mut applied_by_both: Vec<i64> = a.applied.iter().chain(&b.applied).copied().collect();
    applied_by_both.sort_unstable();
    assert_eq!(
        applied_by_both, embedded,
        "each migration is applied by exactly one runner"
    );
    assert_eq!(
        applied_versions(&first).await,
        embedded.iter().map(|v| (*v, 1)).collect::<Vec<_>>()
    );
    let queue = queue_versions(&first).await;
    assert_eq!(queue.len(), QUEUE_MIGRATIONS);
    assert!(
        queue.iter().all(|(_, n)| *n == 1),
        "each queue migration is applied once: {queue:?}"
    );
    first.close().await;
    second.close().await;
}

#[tokio::test]
async fn checksum_mismatch_is_reported_as_diverged_with_the_version() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let version = db::embedded_versions().next().expect("one migration");
    sqlx::query("UPDATE _sqlx_migrations SET checksum = '\\x00'::bytea WHERE version = $1")
        .bind(version)
        .execute(&pool)
        .await
        .expect("tamper checksum");

    let err = db::migrate(&pool)
        .await
        .expect_err("diverged database must fail");

    assert!(
        matches!(err, DbError::Diverged { version: v } if v == version),
        "{err:?}"
    );
    assert!(err.to_string().contains(&version.to_string()));
    // The runner releases its lock even on failure: a later runner reports the same error
    // instead of waiting forever.
    let again = db::migrate(&pool).await.expect_err("still diverged");
    assert!(matches!(again, DbError::Diverged { .. }));
    pool.close().await;
}

#[tokio::test]
async fn queue_checksum_mismatch_is_reported_as_diverged() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let version: i64 = sqlx::query_scalar("SELECT min(version) FROM underway._sqlx_migrations")
        .fetch_one(&pool)
        .await
        .expect("first queue migration");
    sqlx::query(
        "UPDATE underway._sqlx_migrations SET checksum = '\\x00'::bytea WHERE version = $1",
    )
    .bind(version)
    .execute(&pool)
    .await
    .expect("tamper checksum");

    let err = db::migrate(&pool)
        .await
        .expect_err("diverged queue schema must fail");

    assert!(
        matches!(err, DbError::Diverged { version: v } if v == version),
        "{err:?}"
    );
    pool.close().await;
}

#[tokio::test]
async fn connect_reports_unavailable_when_nothing_listens() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let settings = DatabaseSettings::from_lookup(|name| match name {
        "DATABASE_URL" => Some(format!("postgres://nobody:secret-pw@127.0.0.1:{port}/none")),
        "VEYTOR_DB_ACQUIRE_TIMEOUT_SECS" => Some("1".into()),
        _ => None,
    })
    .expect("settings");

    let err = db::connect(&settings).await.expect_err("nothing listens");

    assert!(matches!(err, DbError::Unavailable(_)), "{err:?}");
    assert!(!err.to_string().contains("secret-pw"));
}

#[test]
fn settings_name_the_missing_variable_without_printing_values() {
    let err = DatabaseSettings::from_lookup(|_| None).expect_err("missing");
    assert_eq!(
        err,
        ConfigError::Missing {
            name: "DATABASE_URL"
        }
    );
    assert!(err.to_string().contains("DATABASE_URL"));

    let err = DatabaseSettings::from_lookup(|name| match name {
        "DATABASE_URL" => Some("postgres://u:pw@localhost/db".into()),
        "VEYTOR_DB_MAX_CONNECTIONS" => Some("many-pw".into()),
        _ => None,
    })
    .expect_err("invalid");
    assert_eq!(
        err,
        ConfigError::Invalid {
            name: "VEYTOR_DB_MAX_CONNECTIONS"
        }
    );
    assert!(!err.to_string().contains("many-pw"));

    let err = DatabaseSettings::from_lookup(|name| {
        (name == "DATABASE_URL").then(|| "mysql://u:pw@h/db".into())
    })
    .expect_err("wrong scheme");
    assert_eq!(
        err,
        ConfigError::Invalid {
            name: "DATABASE_URL"
        }
    );
}

#[test]
fn settings_have_documented_defaults_and_redact_the_url() {
    let settings = DatabaseSettings::from_lookup(|name| {
        (name == "DATABASE_URL").then(|| "postgres://user:hunter2@db.internal/veytor".into())
    })
    .expect("settings");
    assert_eq!(settings.max_connections, 10);
    assert_eq!(settings.acquire_timeout, Duration::from_secs(5));
    let debug = format!("{settings:?}");
    assert!(!debug.contains("hunter2"), "{debug}");
    assert!(!debug.contains("db.internal"), "{debug}");
}

/// ADR 0007 §1: guarded writes bound each lock wait by `VEYTOR_DB_LOCK_TIMEOUT_MS`, two seconds
/// unless configured; zero or text is refused.
#[test]
fn the_lock_timeout_defaults_to_two_seconds_and_is_configurable() {
    let url = || Some("postgres://u:pw@localhost/db".to_owned());
    let settings = DatabaseSettings::from_lookup(|name| match name {
        "DATABASE_URL" => url(),
        _ => None,
    })
    .expect("settings");
    assert_eq!(settings.lock_timeout, std::time::Duration::from_secs(2));
    let settings = DatabaseSettings::from_lookup(|name| match name {
        "DATABASE_URL" => url(),
        "VEYTOR_DB_LOCK_TIMEOUT_MS" => Some("750".into()),
        _ => None,
    })
    .expect("settings");
    assert_eq!(settings.lock_timeout, std::time::Duration::from_millis(750));
    for bad in ["0", "two", "-1"] {
        let err = DatabaseSettings::from_lookup(|name| match name {
            "DATABASE_URL" => url(),
            "VEYTOR_DB_LOCK_TIMEOUT_MS" => Some(bad.into()),
            _ => None,
        })
        .expect_err("invalid");
        assert_eq!(
            err,
            ConfigError::Invalid {
                name: "VEYTOR_DB_LOCK_TIMEOUT_MS"
            },
            "{bad}"
        );
    }
}
