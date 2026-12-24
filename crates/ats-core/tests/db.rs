//! Database pool and migration runner against a real PostgreSQL 17 server.
//!
//! Every test gets its own empty database from `TEST_DATABASE_URL` (or `DATABASE_URL`).

use std::borrow::Cow;
use std::time::Duration;

use ats_core::auth::{link_token::LinkToken, sessions::SessionToken};
use ats_core::config::{ConfigError, DatabaseSettings};
use ats_core::db::{self, DbError};
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::migrate::Migrator;
use sqlx::{PgPool, Postgres, Transaction};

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

struct LegacyPortalCredentials {
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    link: LinkToken,
    session: SessionToken,
}

/// Simulate a legacy API transaction using the schema before email binding.
async fn legacy_portal_writer(
    pool: &PgPool,
    now: Timestamp,
) -> (LegacyPortalCredentials, Transaction<'_, Postgres>) {
    let previous = Migrator {
        migrations: Cow::Owned(
            db::MIGRATOR
                .iter()
                .filter(|migration| migration.version < 20261219000000)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    previous.run(pool).await.unwrap();

    let (org, unit) = testing::create_organization(pool, "portal-migration").await;
    let candidate = testing::insert_candidate(
        pool,
        org,
        unit,
        UserId::new(),
        "Ana Example",
        "ana@example.com",
        now,
    )
    .await;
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
         VALUES (gen_random_uuid(), $1, $2, $3, $4, 'link@example.com',
             '2026-12-12T09:59:00Z', '2026-12-13T09:59:00Z')",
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
         VALUES (gen_random_uuid(), $1, $2, $3, $4, 'session@example.com',
             '2026-12-12T09:59:00Z', '2026-12-12T09:59:00Z', '2026-12-12T10:29:00Z',
             '2026-12-12T11:59:00Z')",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(&session.hash()[..])
    .execute(&mut *tx)
    .await
    .unwrap();
    // Before the upgrade, an email correction leaves credentials for the old address in place.
    let correction = sqlx::query(
        "UPDATE candidates SET email = $4
         WHERE organization_id = $1 AND business_unit_id = $2 AND id = $3",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind("corrected@example.com")
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(correction.rows_affected(), 1);

    (
        LegacyPortalCredentials {
            org,
            unit,
            candidate,
            link,
            session,
        },
        tx,
    )
}

#[tokio::test]
async fn migrating_existing_portal_credentials_revokes_them_and_accepts_new_links() {
    use ats_core::ai::clock::ManualClock;
    use ats_core::portal;

    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    let now = "2026-12-12T10:00:00Z".parse().unwrap();
    let (legacy, mut tx) = legacy_portal_writer(&pool, now).await;
    let LegacyPortalCredentials {
        org,
        unit,
        candidate,
        link,
        session,
    } = legacy;

    // The migration must wait for the legacy transaction to commit, then delete its credentials.
    let writer_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    let (migration, ()) = tokio::join!(db::migrate(&pool), async {
        testing::until_someone_waits_on(&pool, writer_pid).await;
        tx.commit().await.unwrap();
    });
    migration.unwrap();

    let clock = ManualClock::new(now);
    assert!(testing::snapshot(&pool, "portal_links").await.is_empty());
    assert!(testing::snapshot(&pool, "portal_sessions").await.is_empty());
    assert!(
        portal::sessions::authenticate(&pool, &ats_core::testing::digest_keys(), &session, &clock)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        portal::links::redeem(
            &pool,
            &ats_core::testing::digest_keys(),
            &link,
            &clock,
            None
        )
        .await,
        Err(portal::links::RedeemError::InvalidToken)
    ));

    let mut tx = testing::tenant_tx(&pool, org).await;
    let fresh = portal::links::create_for_candidate(
        &mut tx,
        &ats_core::testing::digest_keys(),
        unit,
        candidate,
        Some("corrected@example.com"),
        now,
        "example.com",
    )
    .await
    .unwrap()
    .expect("a candidate with an email gets a link");
    tx.commit().await.unwrap();
    let opened = portal::links::redeem(
        &pool,
        &ats_core::testing::digest_keys(),
        &fresh.token,
        &clock,
        None,
    )
    .await
    .unwrap();
    assert_eq!(opened.principal.candidate_id, candidate);
    let principal = portal::sessions::authenticate(
        &pool,
        &ats_core::testing::digest_keys(),
        &opened.token,
        &clock,
    )
    .await
    .unwrap()
    .expect("the session opened after the migration authenticates");
    assert_eq!(principal.candidate_id, candidate);
    pool.close().await;
}

#[tokio::test]
async fn a_failed_portal_credential_migration_changes_nothing_and_succeeds_when_repeated() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    let now = "2026-12-12T10:00:00Z".parse().unwrap();
    let (_legacy, tx) = legacy_portal_writer(&pool, now).await;
    tx.commit().await.unwrap();
    let links = testing::snapshot(&pool, "portal_links").await;
    let sessions = testing::snapshot(&pool, "portal_sessions").await;
    assert_eq!((links.len(), sessions.len()), (1, 1));

    // A column the migration adds already exists, so it fails after its deletes and its first
    // ALTER: the whole migration is one transaction and rolls back.
    sqlx::query("ALTER TABLE portal_sessions ADD COLUMN email_sha256 bytea")
        .execute(&pool)
        .await
        .unwrap();
    assert!(db::migrate(&pool).await.is_err(), "the migration fails");
    assert_eq!(testing::snapshot(&pool, "portal_links").await, links);
    assert_eq!(
        testing::snapshot(&pool, "portal_sessions").await.len(),
        sessions.len()
    );
    let bound: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM information_schema.columns
         WHERE table_name = 'portal_links' AND column_name = 'email_sha256')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!bound, "the first ALTER rolled back with the rest");

    // Repairing the cause and running again completes the cutover.
    sqlx::query("ALTER TABLE portal_sessions DROP COLUMN email_sha256")
        .execute(&pool)
        .await
        .unwrap();
    db::migrate(&pool).await.unwrap();
    assert!(testing::snapshot(&pool, "portal_links").await.is_empty());
    assert!(testing::snapshot(&pool, "portal_sessions").await.is_empty());
    pool.close().await;
}

#[tokio::test]
async fn portal_credentials_after_a_stop_then_start_upgrade() {
    use ats_core::ai::clock::ManualClock;
    use ats_core::candidates::{CandidateDraft, validate};
    use ats_core::portal::links::LinkRequest;
    use ats_core::{portal, repo};

    let test_db = TestDatabase::create().await;
    let settings = test_db.settings();
    let now = "2026-12-12T10:00:00Z".parse().unwrap();
    let clock = ManualClock::new(now);
    let old_api = db::connect(&settings).await.unwrap();
    let (legacy, in_flight) = legacy_portal_writer(&old_api, now).await;
    in_flight.commit().await.unwrap();
    old_api.close().await;

    let migrator = db::connect(&settings).await.unwrap();
    db::migrate(&migrator).await.unwrap();
    migrator.close().await;

    let new_api = db::connect(&settings).await.unwrap();
    let LegacyPortalCredentials {
        org,
        unit,
        candidate,
        link,
        session,
    } = legacy;
    assert!(matches!(
        portal::links::redeem(
            &new_api,
            &ats_core::testing::digest_keys(),
            &link,
            &clock,
            None
        )
        .await,
        Err(portal::links::RedeemError::InvalidToken)
    ));
    assert!(
        portal::sessions::authenticate(
            &new_api,
            &ats_core::testing::digest_keys(),
            &session,
            &clock
        )
        .await
        .unwrap()
        .is_none()
    );

    let mut tx = testing::tenant_tx(&new_api, org).await;
    let sign_in = portal::links::create_for_candidate(
        &mut tx,
        &ats_core::testing::digest_keys(),
        unit,
        candidate,
        Some("corrected@example.com"),
        now,
        "example.com",
    )
    .await
    .unwrap()
    .expect("a candidate with an email gets a link");
    let pending = portal::links::create_for_candidate(
        &mut tx,
        &ats_core::testing::digest_keys(),
        unit,
        candidate,
        Some("corrected@example.com"),
        now,
        "example.com",
    )
    .await
    .unwrap()
    .expect("a candidate with an email gets a link");
    tx.commit().await.unwrap();
    let opened = portal::links::redeem(
        &new_api,
        &ats_core::testing::digest_keys(),
        &sign_in.token,
        &clock,
        None,
    )
    .await
    .unwrap();
    assert_eq!(opened.principal.candidate_id, candidate);
    assert!(
        portal::sessions::authenticate(
            &new_api,
            &ats_core::testing::digest_keys(),
            &opened.token,
            &clock
        )
        .await
        .unwrap()
        .is_some()
    );

    let corrected_email = "current@example.com";
    let corrected = validate(
        CandidateDraft {
            full_name: "Ana Example".to_owned(),
            email: Some(corrected_email.to_owned()),
            phone: None,
            phone_country_code: None,
            tax_id: None,
            linkedin_url: None,
            postal_code: None,
            country_code: None,
            locale: None,
        },
        &ats_core::candidates::ValidationContext {
            organization: org,
            unit_country: ats_core::country_packs::CountryCode::parse("US").unwrap(),
            keys: &ats_core::testing::digest_keys(),
        },
    )
    .unwrap();
    let mut tx = testing::tenant_tx(&new_api, org).await;
    let updated = repo::candidates::update(
        &mut tx,
        &ats_core::testing::digest_keys(),
        unit,
        candidate,
        &corrected,
        now,
        now,
    )
    .await
    .unwrap()
    .expect("the email correction succeeds")
    .0;
    assert_eq!(updated.email.as_deref(), Some(corrected_email));
    tx.commit().await.unwrap();

    assert!(matches!(
        portal::links::redeem(
            &new_api,
            &ats_core::testing::digest_keys(),
            &pending.token,
            &clock,
            None
        )
        .await,
        Err(portal::links::RedeemError::InvalidToken)
    ));
    assert!(
        portal::sessions::authenticate(
            &new_api,
            &ats_core::testing::digest_keys(),
            &opened.token,
            &clock
        )
        .await
        .unwrap()
        .is_none()
    );

    let LinkRequest::Prepared(links) = portal::links::request(
        &new_api,
        &ats_core::testing::digest_keys(),
        "portal-migration",
        corrected_email,
        now,
        "example.com",
    )
    .await
    .unwrap() else {
        panic!("the corrected address can request a fresh link");
    };
    let [fresh] = links.as_slice() else {
        panic!("the corrected address has one matching candidate");
    };
    let opened = portal::links::redeem(
        &new_api,
        &ats_core::testing::digest_keys(),
        &fresh.token,
        &clock,
        None,
    )
    .await
    .unwrap();
    let principal = portal::sessions::authenticate(
        &new_api,
        &ats_core::testing::digest_keys(),
        &opened.token,
        &clock,
    )
    .await
    .unwrap()
    .expect("sign-in works after the email correction");
    assert_eq!(principal.candidate_id, candidate);
    new_api.close().await;
}

#[tokio::test]
async fn guarded_portal_operations_use_read_committed_with_a_repeatable_read_role_default() {
    use ats_core::ai::clock::ManualClock;
    use ats_core::ids::UserId;
    use ats_core::{portal, repo, testing};

    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();

    // Limit the role setting to this test's database. It takes effect on new connections.
    let set_role_default: String = sqlx::query_scalar(
        "SELECT format('ALTER ROLE CURRENT_USER IN DATABASE %I
                        SET default_transaction_isolation TO %L',
                       current_database(), 'repeatable read')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(&set_role_default).execute(&pool).await.unwrap();

    // Assert isolation from inside the transactions that the public portal operations open.
    sqlx::raw_sql(
        "CREATE FUNCTION assert_portal_read_committed() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF current_setting('transaction_isolation') <> 'read committed' THEN
                 RAISE EXCEPTION 'expected read committed, got %',
                     current_setting('transaction_isolation');
             END IF;
             IF TG_OP = 'DELETE' THEN
                 RETURN OLD;
             END IF;
             RETURN NEW;
         END;
         $$;
         CREATE TRIGGER portal_link_isolation BEFORE UPDATE ON portal_links
             FOR EACH ROW EXECUTE FUNCTION assert_portal_read_committed();
         CREATE TRIGGER portal_session_isolation BEFORE UPDATE OR DELETE ON portal_sessions
             FOR EACH ROW EXECUTE FUNCTION assert_portal_read_committed();",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let pool = db::connect(&test_db.settings()).await.unwrap();
    let default_isolation: String = sqlx::query_scalar("SHOW default_transaction_isolation")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(default_isolation, "repeatable read");

    let now = "2026-12-12T10:00:00Z".parse().unwrap();
    let (org, unit) = testing::create_organization(&pool, "portal-isolation").await;
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        UserId::new(),
        "Ana Example",
        "ana@example.com",
        now,
    )
    .await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let link = portal::links::create_for_candidate(
        &mut tx,
        &ats_core::testing::digest_keys(),
        unit,
        candidate,
        Some("ana@example.com"),
        now,
        "example.com",
    )
    .await
    .unwrap()
    .expect("a candidate with an email gets a link");
    tx.commit().await.unwrap();

    let clock = ManualClock::new(now);
    let opened = portal::links::redeem(
        &pool,
        &ats_core::testing::digest_keys(),
        &link.token,
        &clock,
        None,
    )
    .await
    .expect("link redemption runs at read committed");
    // Move the clock past the extension interval to exercise the session update.
    clock.advance(portal::EXTEND_INTERVAL + Duration::from_secs(1));
    let principal = portal::sessions::authenticate(
        &pool,
        &ats_core::testing::digest_keys(),
        &opened.token,
        &clock,
    )
    .await
    .expect("session authentication runs at read committed")
    .expect("the session is current");
    let mut tx = principal
        .begin(&pool, portal::PortalAccess::Write, &clock)
        .await
        .unwrap()
        .expect("the guarded transaction opens");
    assert!(
        repo::portal::delete_session(&mut tx, unit, candidate, principal.session_id)
            .await
            .expect("the guarded transaction runs at read committed")
    );
    tx.commit().await.unwrap();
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
