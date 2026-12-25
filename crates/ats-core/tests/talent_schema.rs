//! Talent pool storage guarantees under the application database role, and the role split of
//! ADR 0012 section 2.
//!
//! The index role is named `talvoro_index` and roles belong to the whole cluster, so each test
//! that needs one runs the statements under a role name of its own. The event trigger of
//! `docs/deployment/database.md` needs a superuser and is not exercised here.

use std::sync::Arc;

use ats_core::ai::ManualClock;
use ats_core::db;
use ats_core::ids::{OrganizationId, UserId};
use ats_core::portal::sessions;
use ats_core::privacy::ExportAudience;
use ats_core::privacy::registry::{CandidateRef, CurrentKeys, PROVIDERS};
use ats_core::secret::Secret;
use ats_core::talent::hnsw::{ExecutorError, IndexExecutor};
use ats_core::testing::{self, TestDatabase, tenant_tx};
use sqlx::{Connection, PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

const AT: &str = "2026-01-01T09:00:00Z";
const MIGRATION: &str = include_str!("../../../migrations/20261230000300_talent_pool_contract.sql");
const VERSION: i64 = 20261230000300;
const CHECK_VIOLATION: &str = "23514";
const UNIQUE_VIOLATION: &str = "23505";
const FOREIGN_KEY_VIOLATION: &str = "23503";
const DENIED: &str = "42501";
const TRUNCATE_REFUSED: &str = "55000";
const TRUNCATE: &str = "TRUNCATE talent_profile_embeddings";
const EMBEDDINGS: &str = "talent_profile_embeddings";
const REGISTRY: &str = "talent_hnsw_indexes";

/// Every statement gets the same parameters: `$1` organization, `$2` unit, `$3` candidate,
/// `$4` document, `$5` parse, `$6` profile.
const PARAMETERS: &str =
    "WITH p AS (SELECT $1::uuid AS org, $2::uuid AS unit, $3::uuid AS candidate,
    $4::uuid AS document, $5::uuid AS parse, $6::uuid AS profile) ";

const DOCUMENT: &str = "
INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id, kind,
    object_key, content_kind, size_bytes, sha256, created_at)
SELECT document, org, unit, candidate, 'resume', 'key/' || document, 'pdf', 10, repeat('a', 64),
    now() FROM p";

const PARSE: &str = "
INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id, document_id,
    status, extractor, parser_version, received_on, created_at)
SELECT parse, org, unit, candidate, document, 'pending', 'pdf_text', 'rp1', '2026-01-01', now()
FROM p";

const PROFILE: &str = "
INSERT INTO talent_profiles (id, organization_id, business_unit_id, candidate_id,
    resume_parse_id, ai_scoring_grant_id, talent_pool_grant_id, text_config, search_document,
    skill_keys, experience_months, index_version, built_from_digest, refreshed_at)
SELECT profile, org, unit, candidate, parse, gen_random_uuid(), gen_random_uuid(), 'english',
    to_tsvector('english', 'rust engineer'), ARRAY['rust'], 24, 1, sha256('inputs'), now() FROM p";

const EMBEDDING: &str = "
INSERT INTO talent_profile_embeddings (organization_id, business_unit_id, candidate_id,
    talent_profile_id, text_digest, model, dimensions, config_digest, embedding,
    ai_scoring_grant_id, talent_pool_grant_id)
SELECT org, unit, candidate, profile, sha256('text'), 'model', 3, repeat('b', 64), '[1,2,3]',
    gen_random_uuid(), gen_random_uuid() FROM p";

const QUERY_EMBEDDING: &str = "
INSERT INTO talent_query_embeddings (organization_id, business_unit_id, config_digest,
    text_digest, model, dimensions, embedding, created_at, last_used_at)
SELECT org, unit, repeat('b', 64), sha256('query'), 'model', 3, '[1,2,3]', now(), now() FROM p";

const INDEX: &str = "
INSERT INTO talent_hnsw_indexes (id, organization_id, business_unit_id, config_digest,
    dimensions, state, created_at, state_changed_at)
SELECT gen_random_uuid(), org, unit, repeat('b', 64), 768, 'building', now(), now() FROM p";

/// In an order that satisfies the foreign keys.
const ROWS: [(&str, &str); 6] = [
    ("candidate_documents", DOCUMENT),
    ("resume_parses", PARSE),
    ("talent_profiles", PROFILE),
    (EMBEDDINGS, EMBEDDING),
    ("talent_query_embeddings", QUERY_EMBEDDING),
    (REGISTRY, INDEX),
];

const TALENT_TABLES: [&str; 4] = [
    "talent_profiles",
    EMBEDDINGS,
    "talent_query_embeddings",
    REGISTRY,
];

#[derive(Clone, Copy)]
struct Tenant {
    org: OrganizationId,
    ids: [Uuid; 6],
}

async fn database() -> (TestDatabase, PgPool) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (database, pool)
}

async fn tenant(pool: &PgPool, name: &str) -> Tenant {
    let (org, unit) = testing::create_organization(pool, name).await;
    let email = format!("{name}@example.test");
    let at = AT.parse().unwrap();
    let candidate = testing::insert_candidate(
        pool,
        org,
        unit,
        UserId::new(),
        "Example Candidate",
        &email,
        at,
    )
    .await;
    Tenant {
        org,
        ids: [
            org.as_uuid(),
            unit.as_uuid(),
            candidate.as_uuid(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        ],
    }
}

async fn run(connection: &mut PgConnection, sql: &str, ids: [Uuid; 6]) -> Result<u64, sqlx::Error> {
    let statement = format!("{PARAMETERS}{sql}");
    let mut query = sqlx::query(&statement);
    for id in ids {
        query = query.bind(id);
    }
    Ok(query.execute(connection).await?.rows_affected())
}

/// A transaction scoped to one organization.
async fn scoped(pool: &PgPool, org: OrganizationId) -> Transaction<'_, Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn seed(pool: &PgPool, tenant: Tenant) {
    let mut tx = scoped(pool, tenant.org).await;
    for (table, sql) in ROWS {
        let inserted = run(&mut tx, sql, tenant.ids).await;
        assert_eq!(inserted.expect(table), 1, "{table}");
    }
    tx.commit().await.unwrap();
}

async fn count(connection: &mut PgConnection, table: &str) -> i64 {
    sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
        .fetch_one(connection)
        .await
        .unwrap()
}

fn state(error: sqlx::Error) -> String {
    error
        .as_database_error()
        .and_then(|database| database.code())
        .unwrap_or_else(|| panic!("not a database error: {error}"))
        .into_owned()
}

async fn refused(connection: &mut PgConnection, sql: &str) -> String {
    let mut tx = connection.begin().await.unwrap();
    let error = sqlx::raw_sql(sql).execute(&mut *tx).await.expect_err(sql);
    state(error)
}

async fn owner_of_embeddings(pool: &PgPool) -> (bool, String) {
    sqlx::query_as(
        "SELECT tableowner = current_user, tableowner::text FROM pg_tables
         WHERE schemaname = 'public' AND tablename = 'talent_profile_embeddings'",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn another_organization_reads_and_changes_no_talent_row() {
    let (_database, pool) = database().await;
    let (a, b) = (
        tenant(&pool, "talent-a").await,
        tenant(&pool, "talent-b").await,
    );
    seed(&pool, a).await;
    seed(&pool, b).await;

    for table in TALENT_TABLES {
        let mut tx = scoped(&pool, a.org).await;
        assert_eq!(count(&mut tx, table).await, 1, "{table}");
        let other = format!("DELETE FROM {table} WHERE organization_id = '{}'", b.ids[0]);
        let deleted = sqlx::query(&other).execute(&mut *tx).await.unwrap();
        assert_eq!(deleted.rows_affected(), 0, "{table}");
        tx.commit().await.unwrap();
        assert_eq!(
            count(&mut pool.acquire().await.unwrap(), table).await,
            0,
            "{table}"
        );
    }
    for (table, sql) in &ROWS[2..] {
        let mut tx = scoped(&pool, a.org).await;
        let error = run(&mut tx, sql, b.ids).await.expect_err(table);
        assert_eq!(state(error), DENIED, "{table}");
    }
}

#[tokio::test]
async fn keys_and_checks_hold() {
    let (_database, pool) = database().await;
    let a = tenant(&pool, "talent-checks").await;
    seed(&pool, a).await;

    let cases = [
        (PROFILE, UNIQUE_VIOLATION),
        (EMBEDDING, UNIQUE_VIOLATION),
        (QUERY_EMBEDDING, UNIQUE_VIOLATION),
        (INDEX, UNIQUE_VIOLATION),
        (
            "UPDATE talent_profiles SET latitude = 1 FROM p WHERE id = p.profile",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE talent_profiles SET latitude = 1, longitude = 1 FROM p WHERE id = p.profile",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE talent_profiles SET text_config = 'german' FROM p WHERE id = p.profile",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE talent_profile_embeddings SET dimensions = 4 FROM p
             WHERE talent_profile_id = p.profile",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE talent_profile_embeddings SET talent_profile_id = gen_random_uuid() FROM p
             WHERE talent_profile_id = p.profile",
            FOREIGN_KEY_VIOLATION,
        ),
        (
            "UPDATE candidates SET desired_pay_min_cents = 1 FROM p WHERE id = p.candidate",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE candidates SET desired_pay_min_cents = 100000000001,
             desired_pay_currency = 'USD', desired_pay_period = 'year' FROM p
             WHERE id = p.candidate",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE candidates SET desired_contract_types = array_fill('x'::text, ARRAY[11])
             FROM p WHERE id = p.candidate",
            CHECK_VIOLATION,
        ),
    ];
    for (sql, expected) in cases {
        let mut tx = scoped(&pool, a.org).await;
        let error = run(&mut tx, sql, a.ids).await.expect_err(sql);
        assert_eq!(state(error), expected, "{sql}");
    }

    let mut tx = scoped(&pool, a.org).await;
    let stated = "UPDATE candidates SET desired_pay_min_cents = 0, desired_pay_currency = 'USD',
        desired_pay_period = 'hour' FROM p WHERE id = p.candidate";
    assert_eq!(run(&mut tx, stated, a.ids).await.unwrap(), 1);
    let removed = run(&mut tx, "DELETE FROM talent_profiles", a.ids).await;
    assert_eq!(removed.unwrap(), 1);
    assert_eq!(count(&mut tx, EMBEDDINGS).await, 0);
}

#[tokio::test]
async fn a_candidates_own_export_answers_and_their_erasure_takes_the_profile() {
    let (_database, pool) = database().await;
    let a = tenant(&pool, "talent-privacy").await;
    seed(&pool, a).await;
    let reference = CandidateRef {
        business_unit_id: ats_core::ids::BusinessUnitId::from_uuid(a.ids[1]),
        candidate_id: ats_core::ids::CandidateId::from_uuid(a.ids[2]),
        at: AT.parse().unwrap(),
    };
    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"talent_profiles"))
        .unwrap();
    let at = reference.at;
    let (_, token) = testing::insert_portal_session(
        &pool,
        a.org,
        reference.business_unit_id,
        reference.candidate_id,
        "talent@example.test",
        at,
    )
    .await;
    let clock = ManualClock::new(at);
    let principal = sessions::authenticate(&pool, &testing::digest_keys(), &token, &clock)
        .await
        .unwrap()
        .unwrap();
    let audience = ExportAudience::Candidate(principal);
    let mut tx = tenant_tx(&pool, a.org).await;
    let exported = provider
        .export(&mut tx, &reference, &audience, &CurrentKeys::default())
        .await
        .expect("export");
    assert_eq!(exported["talent_pool"]["in_talent_pool"], false);

    provider
        .erase(&mut tx, &reference, &CurrentKeys::default())
        .await
        .expect("erase");
    tx.commit().await.unwrap();
    let mut tx = scoped(&pool, a.org).await;
    assert_eq!(count(&mut tx, "talent_profiles").await, 0);
    assert_eq!(count(&mut tx, EMBEDDINGS).await, 0);
}

#[tokio::test]
async fn a_single_role_install_keeps_its_owner_and_refuses_a_truncate() {
    let (_database, pool) = database().await;
    let exists: bool = sqlx::query_scalar("SELECT to_regrole('talvoro_index') IS NOT NULL")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!exists, "this test needs a cluster without the index role");

    assert!(owner_of_embeddings(&pool).await.0);
    let mut connection = pool.acquire().await.unwrap();
    assert_eq!(refused(&mut connection, TRUNCATE).await, TRUNCATE_REFUSED);
}

/// A login role of this test alone, a member of nothing, which the current role administers.
struct IndexRole {
    name: String,
    password: String,
}

impl IndexRole {
    async fn create(pool: &PgPool) -> Self {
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

    async fn connect(&self, database: &TestDatabase) -> PgConnection {
        let settings = database.settings();
        let options = settings.connect_options.expose().clone();
        PgConnection::connect_with(&options.username(&self.name).password(&self.password))
            .await
            .unwrap()
    }

    async fn drop(self, pool: &PgPool) {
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

/// The role-split assertions of ADR 0012 section 2 that need no superuser, for a database whose
/// embeddings table `role` has taken over.
async fn assert_role_split(database: &TestDatabase, pool: &PgPool, role: &IndexRole) {
    assert_eq!(owner_of_embeddings(pool).await.1, role.name);
    let (a, b) = (tenant(pool, "split-a").await, tenant(pool, "split-b").await);
    seed(pool, a).await;
    seed(pool, b).await;
    let mut index = role.connect(database).await;

    // Every other table is denied, and nothing but the registry's three grants is held.
    let reachable: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname || ':' || p.privilege
         FROM pg_class c
         JOIN pg_namespace n ON n.oid = c.relnamespace
         CROSS JOIN unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE',
             'REFERENCES', 'TRIGGER']) AS p(privilege)
         WHERE n.nspname NOT IN ('pg_catalog', 'information_schema')
           AND c.relkind IN ('r', 'p', 'v', 'm', 'f') AND c.relname <> 'talent_profile_embeddings'
           AND has_schema_privilege($1, n.oid, 'USAGE')
           AND has_table_privilege($1, c.oid, p.privilege)
         ORDER BY 1",
    )
    .bind(&role.name)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        reachable,
        ["DELETE", "SELECT", "UPDATE"].map(|p| format!("{REGISTRY}:{p}"))
    );
    for table in ["candidates", "talent_profiles", "privacy_consents"] {
        let sql = format!("SELECT 1 FROM {table}");
        assert_eq!(refused(&mut index, &sql).await, DENIED, "{table}");
    }

    // With no setting it sees no row. Under system scope it reaches both organizations: the
    // residual the ADR accepts.
    for table in [EMBEDDINGS, REGISTRY] {
        assert_eq!(count(&mut index, table).await, 0, "{table}");
    }
    let mut tx = index.begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL talvoro.system_access = 'on'")
        .execute(&mut *tx)
        .await
        .unwrap();
    for table in [EMBEDDINGS, REGISTRY] {
        assert_eq!(count(&mut tx, table).await, 2, "{table}");
    }
    let updated = sqlx::query("UPDATE talent_hnsw_indexes SET state = 'ready'")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(updated.rows_affected(), 2);
    drop(tx);

    assert_eq!(refused(&mut index, TRUNCATE).await, DENIED);
    // The owner role inherits the revoked privilege, so only a role that holds it reaches the
    // trigger.
    let mut owner = pool.acquire().await.unwrap();
    assert_eq!(refused(&mut owner, TRUNCATE).await, DENIED);
    let holder = IndexRole::create(pool).await;
    sqlx::raw_sql(&format!(
        r#"GRANT TRUNCATE ON talent_profile_embeddings TO "{}""#,
        holder.name
    ))
    .execute(pool)
    .await
    .unwrap();
    let mut truncating = holder.connect(database).await;
    assert_eq!(refused(&mut truncating, TRUNCATE).await, TRUNCATE_REFUSED);
    truncating.close().await.unwrap();
    holder.drop(pool).await;

    let kept = "talent_profile_embeddings_kept_idx";
    for ddl in [
        format!(
            "CREATE INDEX CONCURRENTLY {kept} ON talent_profile_embeddings
             USING hnsw ((embedding::vector(3)) vector_cosine_ops) WHERE dimensions = 3"
        ),
        format!("DROP INDEX CONCURRENTLY {kept}"),
    ] {
        sqlx::raw_sql(&ddl).execute(&mut index).await.expect(&ddl);
    }

    // A purge through the profile still cascades to the table the application no longer owns.
    let mut tx = scoped(pool, a.org).await;
    assert_eq!(
        run(&mut tx, "DELETE FROM talent_profiles", a.ids)
            .await
            .unwrap(),
        1
    );
    assert_eq!(count(&mut tx, EMBEDDINGS).await, 0);
    drop(tx);
    index.close().await.unwrap();

    // The executor, as this role, builds the registered indexes of every organization.
    let executor = executor(database, role);
    executor.check_ownership().await.unwrap();
    executor.run_once().await.unwrap();
    let ready: i64 = {
        let mut tx = pool.begin().await.unwrap();
        sqlx::raw_sql("SET LOCAL talvoro.system_access = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query_scalar(
            "SELECT count(*) FROM talent_hnsw_indexes h
             JOIN pg_index i ON i.indexrelid =
                 to_regclass('talent_hnsw_' || replace(h.id::text, '-', ''))
             WHERE h.state = 'ready' AND i.indisvalid",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap()
    };
    assert_eq!(ready, 2);
}

fn executor(database: &TestDatabase, role: &IndexRole) -> IndexExecutor {
    let options = database.settings().connect_options.expose().clone();
    IndexExecutor::new(
        Secret::new(options.username(&role.name).password(&role.password)),
        Arc::new(ManualClock::new(AT.parse().unwrap())),
    )
}

#[tokio::test]
async fn the_migration_hands_the_embeddings_to_an_existing_index_role() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    let role = IndexRole::create(&pool).await;
    for migration in sqlx::migrate!("../../migrations").iter() {
        let sql = if migration.version == VERSION {
            MIGRATION.replace("talvoro_index", &role.name)
        } else if migration.version < VERSION {
            migration.sql.to_string()
        } else {
            continue;
        };
        let mut tx = pool.begin().await.unwrap();
        sqlx::raw_sql(&sql)
            .execute(&mut *tx)
            .await
            .unwrap_or_else(|error| panic!("{}: {error}", migration.version));
        tx.commit().await.unwrap();
    }
    assert_role_split(&database, &pool, &role).await;
    pool.close().await;
    let admin = db::connect(&database.settings()).await.unwrap();
    role.drop(&admin).await;
}

#[tokio::test]
async fn the_documented_statements_adopt_a_role_created_after_the_migration() {
    let (database, pool) = database().await;
    let role = IndexRole::create(&pool).await;
    assert!(owner_of_embeddings(&pool).await.0);
    assert!(matches!(
        executor(&database, &role).check_ownership().await,
        Err(ExecutorError::NotTheOwner)
    ));
    let document = include_str!("../../../docs/deployment/database.md");
    let (_, rest) = document
        .split_once("<!-- talent-index-adoption -->\n\n```sql\n")
        .expect("the adoption statements");
    let (statements, _) = rest.split_once("```").unwrap();
    sqlx::raw_sql(
        &statements
            .replace("talvoro_index", &role.name)
            .replace("talvoro_owner", "current_user"),
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_role_split(&database, &pool, &role).await;
    role.drop(&pool).await;
}

#[tokio::test]
async fn anonymizing_a_candidate_removes_their_job_preferences() {
    let (_database, pool) = database().await;
    let a = tenant(&pool, "talent-anonymize").await;
    let mut tx = scoped(&pool, a.org).await;
    let stated = "UPDATE candidates SET desired_pay_min_cents = 1, desired_pay_currency = 'USD',
        desired_pay_period = 'year', desired_contract_types = ARRAY['x'] FROM p
        WHERE id = p.candidate";
    assert_eq!(run(&mut tx, stated, a.ids).await.unwrap(), 1);
    tx.commit().await.unwrap();

    let reference = CandidateRef {
        business_unit_id: ats_core::ids::BusinessUnitId::from_uuid(a.ids[1]),
        candidate_id: ats_core::ids::CandidateId::from_uuid(a.ids[2]),
        at: AT.parse().unwrap(),
    };
    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"candidates"))
        .unwrap();
    let mut tx = tenant_tx(&pool, a.org).await;
    provider
        .erase(&mut tx, &reference, &CurrentKeys::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = scoped(&pool, a.org).await;
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM candidates WHERE num_nulls(desired_pay_min_cents,
             desired_pay_currency, desired_pay_period) <> 3 OR desired_contract_types <> '{}'",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(kept, 0);
}
