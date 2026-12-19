//! The board search function stays the one narrow exception to row-level security
//! (ADR 0003 section 7): which role owns it, what that role may do, and who may call it.

use ats_core::db;
use ats_core::testing::TestDatabase;
use sqlx::PgPool;

const FUNCTION: &str = "public.talvoro_search_candidates(uuid, uuid, text)";
const ROLE: &str = "talvoro_search_owner";

async fn migrated() -> (TestDatabase, PgPool) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (database, pool)
}

#[tokio::test]
async fn only_the_search_role_bypasses_row_level_security_and_it_holds_nothing_else() {
    let (_database, pool) = migrated().await;

    let bypassing: Vec<String> = sqlx::query_scalar(
        "SELECT rolname::text FROM pg_roles WHERE rolbypassrls AND NOT rolsuper ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        bypassing,
        [ROLE],
        "the roles that bypass row-level security"
    );

    let (login, inherit, superuser): (bool, bool, bool) =
        sqlx::query_as("SELECT rolcanlogin, rolinherit, rolsuper FROM pg_roles WHERE rolname = $1")
            .bind(ROLE)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        !login && !inherit && !superuser,
        "{ROLE} is NOLOGIN NOINHERIT NOSUPERUSER"
    );

    // It owns exactly one function: this one, with a fixed search path.
    let owned: Vec<(String, bool, Option<Vec<String>>)> = sqlx::query_as(
        "SELECT p.proname::text, p.prosecdef, p.proconfig FROM pg_proc p
         WHERE p.proowner = $1::regrole",
    )
    .bind(ROLE)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        owned,
        [(
            "talvoro_search_candidates".to_owned(),
            true,
            Some(vec!["search_path=pg_catalog, public".to_owned()])
        )]
    );
    let owned_relations: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_class WHERE relowner = $1::regrole")
            .bind(ROLE)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(owned_relations, 0);

    // Its table privileges are exactly the five columns, and nothing at table level.
    let grants: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text, privilege_type::text
         FROM information_schema.column_privileges
         WHERE grantee = $1 AND table_schema = 'public' ORDER BY 2",
    )
    .bind(ROLE)
    .fetch_all(&pool)
    .await
    .unwrap();
    let granted: Vec<_> = grants
        .iter()
        .map(|(table, column, privilege)| (table.as_str(), column.as_str(), privilege.as_str()))
        .collect();
    assert_eq!(
        granted,
        [
            ("candidates", "business_unit_id", "SELECT"),
            ("candidates", "email", "SELECT"),
            ("candidates", "full_name", "SELECT"),
            ("candidates", "id", "SELECT"),
            ("candidates", "organization_id", "SELECT"),
        ]
    );
    let table_level: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.role_table_grants
         WHERE grantee = $1 AND table_schema = 'public'",
    )
    .bind(ROLE)
    .fetch_one(&pool)
    .await
    .unwrap();
    // Column grants are reported per table too; the table's own privileges are only SELECT.
    let non_select: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.role_table_grants
         WHERE grantee = $1 AND table_schema = 'public' AND privilege_type <> 'SELECT'",
    )
    .bind(ROLE)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(non_select, 0, "{table_level} table-level grants");
    let candidate_table: bool =
        sqlx::query_scalar("SELECT has_table_privilege($1, 'public.candidates', 'SELECT')")
            .bind(ROLE)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!candidate_table, "SELECT on the whole table");
    let schema_create: bool =
        sqlx::query_scalar("SELECT has_schema_privilege($1, 'public', 'CREATE')")
            .bind(ROLE)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!schema_create, "CREATE on the schema was handed back");

    // Every member holds it without inheriting its privileges.
    let inheriting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_auth_members WHERE roleid = $1::regrole AND inherit_option",
    )
    .bind(ROLE)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(inheriting, 0);
}

#[tokio::test]
async fn only_roles_that_can_read_candidates_may_call_the_function() {
    let (_database, pool) = migrated().await;

    let public: bool = sqlx::query_scalar(&format!(
        "SELECT has_function_privilege('public', '{FUNCTION}', 'EXECUTE')"
    ))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!public, "PUBLIC can execute the search function");

    // A role that cannot read candidates cannot call it, whatever tenant it names.
    let probe = format!("search_probe_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!(
        r#"CREATE ROLE "{probe}" NOLOGIN NOSUPERUSER NOBYPASSRLS"#
    ))
    .execute(&pool)
    .await
    .unwrap();
    let may: bool = sqlx::query_scalar(&format!(
        "SELECT has_function_privilege($1, '{FUNCTION}', 'EXECUTE')"
    ))
    .bind(&probe)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(&format!(r#"DROP ROLE "{probe}""#))
        .execute(&pool)
        .await
        .unwrap();
    assert!(!may, "a role without SELECT on candidates can execute it");

    // The role the pool connects as can read candidates, so it can call it.
    let caller: bool = sqlx::query_scalar(&format!(
        "SELECT has_function_privilege(current_user, '{FUNCTION}', 'EXECUTE')"
    ))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(caller, "the role that reads candidates cannot execute it");

    // Predefined roles read every table, but they are not the API role: no EXECUTE for them.
    let predefined: bool = sqlx::query_scalar(&format!(
        "SELECT has_function_privilege('pg_read_all_data', '{FUNCTION}', 'EXECUTE')"
    ))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        !predefined,
        "pg_read_all_data can execute the search function"
    );

    // The grantees are exactly the non-superuser, non-predefined roles that read candidates.
    let (granted, readers): (Vec<String>, Vec<String>) = sqlx::query_as(&format!(
        "SELECT
           coalesce((SELECT array_agg(pg_get_userbyid(a.grantee)::text ORDER BY pg_get_userbyid(a.grantee)::text)
                     FROM pg_proc p, aclexplode(p.proacl) a
                     WHERE p.oid = '{FUNCTION}'::regprocedure AND a.grantee <> p.proowner), '{{}}'),
           coalesce((SELECT array_agg(rolname::text ORDER BY rolname) FROM pg_roles
                     WHERE NOT rolsuper AND rolname <> '{ROLE}' AND rolname !~ '^pg_'
                       AND has_table_privilege(oid, 'public.candidates', 'SELECT')), '{{}}')"
    ))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(granted, readers);
}
