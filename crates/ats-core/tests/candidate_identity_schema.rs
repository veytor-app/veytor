//! ATS-002 I1, criteria 1 and 3 (ADR 0010 sections 1, 2, 3 and 6) on a real PostgreSQL 17
//! database: the migration of the four identity keys, the key checks of the table, the three new
//! unique indexes, and `IDENTITY_DIGEST_KEY` with its stored check.

use std::borrow::Cow;

use ats_core::candidates::identity::{DigestKeys, KEY_VARIABLE, KeyError};
use ats_core::config::ConfigError;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::testing::{self, TEST_IDENTITY_DIGEST_KEY, TestDatabase};
use sqlx::migrate::Migrator;
use sqlx::{PgPool, Row};

/// The migration of this slice.
const MIGRATION: i64 = 20261225000000;

async fn connect(test_db: &TestDatabase) -> PgPool {
    db::connect(&test_db.settings()).await.expect("connect")
}

/// Applies every migration before this slice's.
async fn migrate_before(pool: &PgPool) {
    let previous = Migrator {
        migrations: Cow::Owned(
            db::MIGRATOR
                .iter()
                .filter(|migration| migration.version < MIGRATION)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    previous.run(pool).await.expect("the earlier migrations");
}

/// Inserts a live candidate with a phone, as the schema before this slice allowed it, in system
/// scope.
async fn insert_with_phone(
    pool: &PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    name: &str,
    phone: &str,
) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL talvoro.system_access = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email, phone,
             created_by, last_activity_at, retention_until, created_at)
         VALUES (gen_random_uuid(), $1, $2, $3, $4, $5,
             jsonb_build_object('kind', 'user', 'id', gen_random_uuid()::text),
             now(), now() + interval '1 year', now())",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(name)
    .bind(format!(
        "{}@example.com",
        name.to_lowercase().replace(' ', ".")
    ))
    .bind(phone)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn the_migration_refuses_a_unit_that_holds_one_phone_twice_and_names_the_unit_and_the_count()
{
    let test_db = TestDatabase::create().await;
    let pool = connect(&test_db).await;
    migrate_before(&pool).await;
    let (org, unit) = testing::create_organization(&pool, "dup-phone").await;
    let other_unit = testing::create_business_unit(&pool, org, "second").await;
    insert_with_phone(&pool, org, unit, "Ana One", "+14155550123").await;
    insert_with_phone(&pool, org, unit, "Ana Two", "+14155550123").await;
    // The same number in another unit, and a number held once, are fine.
    insert_with_phone(&pool, org, other_unit, "Ana Three", "+14155550123").await;
    insert_with_phone(&pool, org, unit, "Bo", "+14155550199").await;

    let err = db::migrate(&pool)
        .await
        .expect_err("duplicate phones stop the migration");
    let message = format!("{err:?}");
    assert!(
        message.contains(&unit.to_string()),
        "names the unit: {message}"
    );
    assert!(
        message.contains("2 candidates"),
        "names the count: {message}"
    );
    assert!(
        !message.contains("4155550123"),
        "never the number: {message}"
    );
    // Nothing was applied: the migration is one transaction.
    let columns: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.columns
         WHERE table_name = 'candidates' AND column_name = 'linkedin_url'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(columns, 0);

    // Staff clear one of the two; the migration then runs.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL talvoro.system_access = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE candidates SET phone = NULL WHERE full_name = 'Ana Two'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    db::migrate(&pool)
        .await
        .expect("the migration runs once each phone is unique");
    pool.close().await;
}

#[tokio::test]
async fn an_anonymized_candidate_does_not_count_as_a_duplicate_phone() {
    let test_db = TestDatabase::create().await;
    let pool = connect(&test_db).await;
    migrate_before(&pool).await;
    let (org, unit) = testing::create_organization(&pool, "dup-anonymized").await;
    insert_with_phone(&pool, org, unit, "Ana One", "+14155550123").await;
    insert_with_phone(&pool, org, unit, "Ana Two", "+14155550123").await;
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL talvoro.system_access = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    // Erasure nulls every personal column, so the phone is gone with the name.
    sqlx::query(
        "UPDATE candidates SET full_name = NULL, email = NULL, phone = NULL, anonymized_at = now()
         WHERE full_name = 'Ana Two'",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    db::migrate(&pool)
        .await
        .expect("one live holder is not a duplicate");
    pool.close().await;
}

/// Runs `sql` in a tenant transaction of `org` with `$1` the organization and `$2` the unit, and
/// commits it. `None` when it ran; the database's message when it was refused.
async fn try_sql(
    pool: &PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    sql: &str,
) -> Option<String> {
    let mut tx = testing::tenant_tx(pool, org).await;
    match testing::try_execute(&mut tx, sql, org.as_uuid(), unit.as_uuid()).await {
        Ok(_) => {
            tx.commit().await.unwrap();
            None
        }
        Err(message) => Some(message),
    }
}

fn refused_by(outcome: Option<String>, constraint: &str, context: &str) {
    let message = outcome.unwrap_or_else(|| panic!("{context}: the database accepted it"));
    assert!(message.contains(constraint), "{context}: {message}");
}

/// An `INSERT` of a candidate in unit `$2` of organization `$1` with the given extra columns.
fn insert(columns: &str, values: &str) -> String {
    format!(
        "INSERT INTO candidates (id, organization_id, business_unit_id, created_by,
             last_activity_at, retention_until, created_at {columns})
         VALUES (gen_random_uuid(), $1, $2,
             jsonb_build_object('kind', 'user', 'id', gen_random_uuid()::text),
             now(), now(), now() {values})"
    )
}

#[tokio::test]
async fn the_table_says_a_live_candidate_has_a_name_and_a_key_and_an_anonymized_one_holds_none() {
    let test_db = TestDatabase::create().await;
    let pool = connect(&test_db).await;
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "checks").await;
    let digest = "decode(repeat('ab', 32), 'hex')";
    let linkedin = "'https://www.linkedin.com/in/ana-souza'";
    let run = |sql: String| {
        let pool = pool.clone();
        async move { try_sql(&pool, org, unit, &sql).await }
    };

    // Each key alone is enough for a live candidate with a name.
    for (columns, values) in [
        (", full_name, email", ", 'A', 'a@example.com'".to_owned()),
        (
            ", full_name, phone, phone_digest",
            format!(", 'A', '+14155550123', {digest}"),
        ),
        (
            ", full_name, tax_id_kind, tax_id_digest",
            format!(", 'A', 'cpf', {digest}"),
        ),
        (", full_name, linkedin_url", format!(", 'A', {linkedin}")),
    ] {
        assert_eq!(run(insert(columns, &values)).await, None, "{columns}");
    }
    // No key, or no name, is refused by the table itself.
    for (columns, values) in [
        (", full_name", ", 'A'".to_owned()),
        (", email", ", 'nobody@example.com'".to_owned()),
    ] {
        refused_by(
            run(insert(columns, &values)).await,
            "candidates_identity_check",
            columns,
        );
    }
    // The kind and the digest are set together.
    for (columns, values) in [
        (
            ", full_name, email, tax_id_kind",
            ", 'A', 'k@example.com', 'cpf'".to_owned(),
        ),
        (
            ", full_name, email, tax_id_digest",
            format!(", 'A', 'k@example.com', {digest}"),
        ),
    ] {
        refused_by(
            run(insert(columns, &values)).await,
            "candidates_tax_id_pair",
            columns,
        );
    }
    // A digest is 32 bytes, and a profile URL is the canonical form.
    assert!(
        run(insert(
            ", full_name, tax_id_kind, tax_id_digest",
            ", 'A', 'cpf', decode('abcd', 'hex')",
        ))
        .await
        .is_some()
    );
    for url in [
        "http://www.linkedin.com/in/ana-souza",
        "https://linkedin.com/in/ana-souza",
        "https://www.linkedin.com/in/Ana-Souza",
        "https://www.linkedin.com/in/ab",
        "https://www.linkedin.com/in/ana-souza/",
        "https://www.linkedin.com/company/acme",
    ] {
        assert!(
            run(insert(
                ", full_name, linkedin_url",
                &format!(", 'A', '{url}'")
            ))
            .await
            .is_some(),
            "{url}"
        );
    }
    // An anonymized candidate holds no key and no name.
    for (columns, values) in [
        (
            ", anonymized_at, email",
            ", now(), 'a@example.com'".to_owned(),
        ),
        (
            ", anonymized_at, phone",
            ", now(), '+14155550123'".to_owned(),
        ),
        (
            ", anonymized_at, linkedin_url",
            format!(", now(), {linkedin}"),
        ),
        (", anonymized_at, full_name", ", now(), 'A'".to_owned()),
        (
            ", anonymized_at, postal_code",
            ", now(), '94103'".to_owned(),
        ),
        (
            ", anonymized_at, tax_id_kind, tax_id_digest",
            format!(", now(), 'cpf', {digest}"),
        ),
    ] {
        refused_by(
            run(insert(columns, &values)).await,
            "candidates_anonymized_check",
            columns,
        );
    }
    assert_eq!(run(insert(", anonymized_at", ", now()")).await, None);
    pool.close().await;
}

#[tokio::test]
async fn each_key_is_unique_per_unit_among_candidates_that_are_not_anonymized() {
    let test_db = TestDatabase::create().await;
    let pool = connect(&test_db).await;
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "unique").await;
    let other = testing::create_business_unit(&pool, org, "second").await;
    let digest = "decode(repeat('cd', 32), 'hex')";
    let keys = [
        (
            ", full_name, email",
            ", 'A', 'ana@example.com'".to_owned(),
            "candidates_unit_email_idx",
        ),
        (
            ", full_name, phone, phone_digest",
            format!(", 'A', '+14155550123', {digest}"),
            "candidates_unit_phone_idx",
        ),
        (
            ", full_name, linkedin_url",
            ", 'A', 'https://www.linkedin.com/in/ana-souza'".to_owned(),
            "candidates_unit_linkedin_idx",
        ),
        (
            ", full_name, tax_id_kind, tax_id_digest",
            format!(", 'A', 'cpf', {digest}"),
            "candidates_unit_tax_id_idx",
        ),
    ];
    for (columns, values, index) in &keys {
        let sql = insert(columns, values);
        assert_eq!(try_sql(&pool, org, unit, &sql).await, None, "{index}");
        // The same key twice in a unit: the index of that key fires.
        refused_by(try_sql(&pool, org, unit, &sql).await, index, index);
        // The same key in a sibling unit is another candidate.
        assert_eq!(try_sql(&pool, org, other, &sql).await, None, "{index}");
    }

    // Erasure releases every key.
    let erase = "UPDATE candidates SET full_name = NULL, email = NULL, phone = NULL,
             phone_digest = NULL, tax_id_kind = NULL, tax_id_digest = NULL, linkedin_url = NULL,
             anonymized_at = now()
         WHERE organization_id = $1 AND business_unit_id = $2";
    assert_eq!(try_sql(&pool, org, unit, erase).await, None);
    for (columns, values, index) in &keys {
        let sql = insert(columns, values);
        assert_eq!(
            try_sql(&pool, org, unit, &sql).await,
            None,
            "{index} after erasure"
        );
    }
    pool.close().await;
}

#[tokio::test]
async fn portal_links_and_sessions_bind_a_proof_kind_and_a_keyed_digest_and_no_unkeyed_hash() {
    let test_db = TestDatabase::create().await;
    let pool = connect(&test_db).await;
    db::migrate(&pool).await.unwrap();
    for table in ["portal_links", "portal_sessions"] {
        let columns: Vec<String> = sqlx::query_scalar(
            "SELECT column_name::text FROM information_schema.columns
             WHERE table_name = $1 ORDER BY column_name",
        )
        .bind(table)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(columns.contains(&"proof_kind".to_owned()), "{table}");
        assert!(columns.contains(&"proof_key_digest".to_owned()), "{table}");
        assert!(!columns.contains(&"email_sha256".to_owned()), "{table}");
    }
    pool.close().await;
}

fn lookup(value: Option<&str>) -> impl Fn(&str) -> Option<String> {
    let value = value.map(str::to_owned);
    move |name| (name == KEY_VARIABLE).then(|| value.clone()).flatten()
}

const OTHER_KEY: &str = "b3RoZXItdGVzdC1pZGVudGl0eS1kaWdlc3Qta2V5ISE=";

#[tokio::test]
async fn the_digest_key_is_required_well_formed_and_the_one_the_database_started_with() {
    let test_db = TestDatabase::create().await;
    let pool = connect(&test_db).await;
    db::migrate(&pool).await.unwrap();

    // Missing and malformed: a configuration error that never carries the value.
    assert!(matches!(
        DigestKeys::load_with(&pool, lookup(None)).await,
        Err(KeyError::Config(ConfigError::Missing { name })) if name == KEY_VARIABLE
    ));
    for bad in ["not base64!", "AAAA", "c2hvcnQ="] {
        let err = DigestKeys::load_with(&pool, lookup(Some(bad)))
            .await
            .unwrap_err();
        assert!(
            matches!(err, KeyError::Config(ConfigError::Invalid { .. })),
            "{bad}: {err:?}"
        );
        assert!(!err.to_string().contains(bad), "{err}");
    }
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_key_check")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored, 0, "a refused key writes nothing");

    // The first start writes the check; the same key starts again; a different valid key is
    // refused.
    DigestKeys::load_with(&pool, lookup(Some(TEST_IDENTITY_DIGEST_KEY)))
        .await
        .expect("the first start");
    DigestKeys::load_with(&pool, lookup(Some(TEST_IDENTITY_DIGEST_KEY)))
        .await
        .expect("the same key starts again");
    let err = DigestKeys::load_with(&pool, lookup(Some(OTHER_KEY)))
        .await
        .unwrap_err();
    assert!(matches!(err, KeyError::Mismatch), "{err:?}");
    assert!(!err.to_string().contains(OTHER_KEY));
    let row = sqlx::query("SELECT count(*) AS n, bool_and(octet_length(check_value) = 32) AS ok FROM identity_key_check")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.get::<i64, _>("n"), 1);
    assert!(row.get::<bool, _>("ok"));
    pool.close().await;
}

#[tokio::test]
async fn a_worker_process_started_with_a_different_key_refuses_to_run() {
    // Every process that computes an identity digest (the API, a worker, a command) gets its
    // keys from `DigestKeys::load`; the workers are built from keys loaded that way.
    let test_db = TestDatabase::create().await;
    let api = connect(&test_db).await;
    db::migrate(&api).await.unwrap();
    DigestKeys::load_with(&api, lookup(Some(TEST_IDENTITY_DIGEST_KEY)))
        .await
        .unwrap();
    let worker_pool = connect(&test_db).await;
    let err = DigestKeys::load_with(&worker_pool, lookup(Some(OTHER_KEY)))
        .await
        .unwrap_err();
    assert!(matches!(err, KeyError::Mismatch), "{err:?}");
    api.close().await;
    worker_pool.close().await;
}

#[tokio::test]
async fn two_concurrent_first_starts_converge_on_one_value() {
    // The same key started twice at once: both run, one row.
    let test_db = TestDatabase::create().await;
    let pool = connect(&test_db).await;
    db::migrate(&pool).await.unwrap();
    let (a, b) = tokio::join!(
        DigestKeys::load_with(&pool, lookup(Some(TEST_IDENTITY_DIGEST_KEY))),
        DigestKeys::load_with(&pool, lookup(Some(TEST_IDENTITY_DIGEST_KEY))),
    );
    a.expect("first");
    b.expect("second");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_key_check")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);
    pool.close().await;

    // Two different keys at the same moment: one wins, the other is refused, and the stored
    // value is the winner's whichever it is.
    let test_db = TestDatabase::create().await;
    let pool = connect(&test_db).await;
    db::migrate(&pool).await.unwrap();
    let (a, b) = tokio::join!(
        DigestKeys::load_with(&pool, lookup(Some(TEST_IDENTITY_DIGEST_KEY))),
        DigestKeys::load_with(&pool, lookup(Some(OTHER_KEY))),
    );
    let outcomes = [a.is_ok(), b.is_ok()];
    assert_eq!(
        outcomes.iter().filter(|ok| **ok).count(),
        1,
        "exactly one key wins: {outcomes:?}"
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_key_check")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);
    pool.close().await;
}
