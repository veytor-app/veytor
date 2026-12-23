//! The read path's guarantees (ADR 0021 A1): a read-only snapshot, a statement ceiling, no
//! database clock, and plans that read by index.

use crate::repo::applications::Cursor;
use std::time::Duration;

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use super::{
    AnalyticsError, AnalyticsSnapshot, Dashboard, DashboardRequest, Period, dashboard, dashboards,
    drilldown,
};
use crate::db::{self, DbError};
use crate::ids::OrganizationId;
use crate::tenancy::{SystemTx, TenantScope};
use crate::testing::{self, TestDatabase};

async fn database() -> (TestDatabase, sqlx::PgPool) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (database, pool)
}

async fn snapshot(pool: &sqlx::PgPool, organization: OrganizationId) -> AnalyticsSnapshot {
    AnalyticsSnapshot::begin(
        pool,
        &TenantScope::new(organization),
        Duration::from_secs(1),
        Duration::from_secs(30),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn the_snapshot_refuses_writes_and_bounds_every_statement() {
    let (database, pool) = database().await;
    let (organization, unit) = testing::create_organization(&pool, "analytics-snapshot").await;

    let mut read = snapshot(&pool, organization).await;
    let refused = sqlx::query("UPDATE business_units SET name = 'x'")
        .execute(read.connection_for_tests())
        .await
        .unwrap_err();
    assert_eq!(
        refused
            .as_database_error()
            .and_then(|e| e.code())
            .as_deref(),
        Some("25006")
    );
    drop(read);

    // A statement that cannot finish in time ends with the budget error, not a lock error.
    let mut blocker = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE jobs IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let mut read = snapshot(&pool, organization).await;
    let request = DashboardRequest {
        dashboard: Dashboard::Executive,
        units: vec![unit],
        period: Period::resolve(None, None, read.as_of()).unwrap(),
        job: None,
    };
    let error = dashboard(&mut read, &request).await.unwrap_err();
    assert!(
        matches!(error, AnalyticsError::Database(DbError::BudgetExceeded)),
        "{error:?}"
    );
    assert_eq!(read.last_widget(), "open_jobs");
    drop(read);
    blocker.rollback().await.unwrap();
    pool.close().await;
    drop(database);
}

#[test]
fn no_statement_reads_the_database_clock() {
    let sources = [
        include_str!("dashboards.rs"),
        include_str!("drilldown.rs"),
        include_str!("sql.rs"),
    ];
    for source in sources {
        let source = source.to_lowercase();
        for clock in [
            "now()",
            "current_timestamp",
            "current_date",
            "clock_timestamp",
            "statement_timestamp",
            "transaction_timestamp",
            "localtimestamp",
        ] {
            assert!(!source.contains(clock), "{clock}");
        }
    }
}

/// One small organization among a large one, so reading by index is what the planner should do.
async fn seed_volume(pool: &sqlx::PgPool, small: Uuid, large: Uuid) {
    let mut tx = SystemTx::begin(pool).await.unwrap();
    for (organization, slug, jobs, per_job) in [(small, "small", 4, 50), (large, "large", 40, 1000)]
    {
        for sql in [
            "INSERT INTO organizations (id, slug, name, created_at) \
             VALUES ($1, 'plan-' || $4, 'Plan', '2026-01-01Z')",
            "INSERT INTO business_units (id, organization_id, name, country_code, currency_code, \
             distance_unit, created_at) \
             VALUES (md5($4 || 'unit')::uuid, $1, 'Unit', 'US', 'USD', 'mi', '2026-01-01Z')",
            "INSERT INTO jobs (id, organization_id, business_unit_id, status, title, \
             location_country_code, currency, created_by, created_at, updated_at, opened_at) \
             SELECT md5($4 || j)::uuid, $1, md5($4 || 'unit')::uuid, 'open', 'Job ' || j, 'US', \
             'USD', '{\"kind\":\"user\",\"id\":\"00000000-0000-0000-0000-000000000000\"}', \
             '2026-01-01Z', '2026-01-01Z', '2026-01-01Z' FROM generate_series(1, $2) j",
            "INSERT INTO pipeline_stages (id, organization_id, business_unit_id, job_id, \
             category, default_key, position, created_at, updated_at) \
             SELECT md5($4 || j || d.key)::uuid, $1, md5($4 || 'unit')::uuid, md5($4 || j)::uuid, \
             d.category, d.key, d.position, '2026-01-01Z', '2026-01-01Z' \
             FROM generate_series(1, $2) j, (VALUES ('active', 'applied', 'C'), \
             ('active', 'interview', 'b'), ('hired', 'hired', 'x'), ('rejected', 'rejected', 'y')) \
             AS d (category, key, position)",
            "INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email, \
             created_by, last_activity_at, retention_until, created_at) \
             SELECT md5($4 || 'c' || j || '.' || i)::uuid, $1, md5($4 || 'unit')::uuid, 'Name', \
             j || '.' || i || '@example.test', \
             '{\"kind\":\"user\",\"id\":\"00000000-0000-0000-0000-000000000000\"}', \
             '2026-02-01Z', '2028-02-01Z', '2026-02-01Z' \
             FROM generate_series(1, $2) j, generate_series(1, $3) i",
            "INSERT INTO applications (id, organization_id, business_unit_id, job_id, \
             candidate_id, current_stage_id, source, stage_entered_at, created_at, updated_at, \
             created_by) \
             SELECT md5($4 || 'a' || j || '.' || i)::uuid, $1, md5($4 || 'unit')::uuid, \
             md5($4 || j)::uuid, md5($4 || 'c' || j || '.' || i)::uuid, \
             md5($4 || j || 'applied')::uuid, 'staff', '2026-02-01Z', '2026-02-01Z', \
             '2026-02-01Z', \
             '{\"kind\":\"user\",\"id\":\"00000000-0000-0000-0000-000000000000\"}' \
             FROM generate_series(1, $2) j, generate_series(1, $3) i",
            "INSERT INTO stage_transitions (id, organization_id, business_unit_id, job_id, \
             application_id, from_stage_id, to_stage_id, moved_by, moved_at) \
             SELECT gen_random_uuid(), $1, md5($4 || 'unit')::uuid, md5($4 || j)::uuid, \
             md5($4 || 'a' || j || '.' || i)::uuid, \
             CASE WHEN m.step > 0 THEN md5($4 || j || 'applied')::uuid END, \
             md5($4 || j || m.key)::uuid, \
             '{\"kind\":\"user\",\"id\":\"00000000-0000-0000-0000-000000000000\"}', \
             timestamptz '2026-02-01Z' + m.step * interval '1 day' \
             FROM generate_series(1, $2) j, generate_series(1, $3) i, \
             (VALUES (0, 'applied'), (1, 'interview'), (2, 'hired')) AS m (step, key)",
        ] {
            // Each statement uses the parameters it names; the others are typed for it.
            let sql = format!("WITH p AS (SELECT $1::uuid, $2::int, $3::int, $4::text) {sql}");
            sqlx::query(&sql)
                .bind(organization)
                .bind(jobs)
                .bind(per_job)
                .bind(slug)
                .execute(tx.conn())
                .await
                .unwrap();
        }
    }
    tx.commit().await.unwrap();
    for table in [
        "jobs",
        "pipeline_stages",
        "candidates",
        "applications",
        "stage_transitions",
        "business_units",
    ] {
        sqlx::query(&format!("ANALYZE {table}"))
            .execute(pool)
            .await
            .unwrap();
    }
}

/// Every node of an `EXPLAIN (FORMAT JSON)` tree.
fn nodes<'a>(node: &'a Value, into: &mut Vec<&'a Value>) {
    into.push(node);
    for child in node["Plans"].as_array().into_iter().flatten() {
        nodes(child, into);
    }
}

fn assert_read_by_index(plan: &Value, sql: &str, reads_transitions: bool) {
    let mut all = Vec::new();
    nodes(&plan[0]["Plan"], &mut all);
    for node in &all {
        let relation = node["Relation Name"].as_str().unwrap_or_default();
        assert!(
            !(node["Node Type"] == "Seq Scan"
                && ["stage_transitions", "applications", "candidates"].contains(&relation)),
            "a sequential scan of {relation}: {sql}\n{plan:#}"
        );
    }
    if reads_transitions {
        assert!(
            all.iter()
                .any(|node| node["Index Name"] == "stage_transitions_analytics_idx"),
            "{sql}\n{plan:#}"
        );
    }
}

#[tokio::test]
async fn every_statement_reads_by_index() {
    let (database, pool) = database().await;
    let (small, large) = (Uuid::new_v4(), Uuid::new_v4());
    seed_volume(&pool, small, large).await;
    let organization = OrganizationId::from_uuid(small);
    let mut read = snapshot(&pool, organization).await;
    let units: Vec<Uuid> = read
        .business_units()
        .await
        .unwrap()
        .iter()
        .map(|unit| unit.as_uuid())
        .collect();
    let as_of = "2026-03-01T00:00:00Z";

    // Each statement with the parameters it takes, and whether it reads the transitions.
    enum Binds {
        Cohort,
        Units,
        Period,
        AsOf,
        Organization,
    }
    let statements = [
        (dashboards::COHORT, Binds::Cohort, true),
        (dashboards::JOB_FUNNEL, Binds::Cohort, true),
        (dashboards::HIRES, Binds::Cohort, true),
        (dashboards::TIME_TO_HIRE, Binds::Cohort, true),
        (dashboards::TIME_TO_FILL, Binds::Cohort, false),
        (dashboards::HIRES_PER_WEEK, Binds::Cohort, true),
        (dashboards::JOBS, Binds::Cohort, true),
        (dashboards::SOURCES, Binds::Cohort, true),
        (dashboards::OPEN_JOBS, Binds::Units, false),
        (dashboards::CONSENTS, Binds::Period, false),
        (dashboards::PRIVACY_REQUESTS, Binds::Period, false),
        (dashboards::LEGAL_HOLDS, Binds::Units, false),
        (dashboards::ANONYMIZED, Binds::Period, false),
        (dashboards::RETENTION_BACKLOG, Binds::AsOf, false),
        (
            dashboards::OBJECT_DELETION_BACKLOG,
            Binds::Organization,
            false,
        ),
    ];
    for (sql, binds, reads_transitions) in statements {
        let job: Option<Uuid> = sql.contains("LEFT JOIN bars").then(|| {
            // The job funnel binds a job.
            Uuid::nil()
        });
        let explain = format!("EXPLAIN (FORMAT JSON) {sql}");
        let query = sqlx::query(&explain).bind(small);

        fn period<'q>(
            query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
            units: &[Uuid],
        ) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
            query
                .bind(units.to_vec())
                .bind("2026-01-15T00:00:00Z")
                .bind("2026-03-01T00:00:00Z")
                .bind("2026-03-01T00:00:00Z")
        }
        let query = match binds {
            Binds::Cohort => period(query, &units).bind(job),
            Binds::Period => period(query, &units),
            Binds::Units => query.bind(units.clone()),
            Binds::AsOf => query.bind(units.clone()).bind(as_of),
            Binds::Organization => query.bind(as_of),
        };
        let row = query
            .fetch_one(read.connection_for_tests())
            .await
            .unwrap_or_else(|error| panic!("{error}: {sql}"));
        let plan: Value = row.get(0);
        assert_read_by_index(&plan, sql, reads_transitions);
    }

    // The drill-down builds its statements from the selection: none, a required threshold with
    // an excluded one and a source, and the list ordered by hire time.
    let selections = [
        drilldown::Selection::default(),
        drilldown::Selection {
            min_rank: Some(3),
            below_rank: Some(4),
            source: Some("staff".to_owned()),
            ..drilldown::Selection::default()
        },
        drilldown::Selection {
            hired: true,
            at_hire: true,
            ..drilldown::Selection::default()
        },
    ];
    let cursor = Cursor {
        entered_at: "2026-02-01T00:00:00Z".parse().unwrap(),
        application: Uuid::nil(),
    };
    for selection in selections {
        let built = drilldown::statements(&selection, Some(cursor), 51);
        for (sql, values) in [
            (&built.total, built.values.clone()),
            (
                &built.page,
                [built.values.clone(), built.page_values.clone()].concat(),
            ),
        ] {
            let explain = format!("EXPLAIN (FORMAT JSON) {sql}");
            let mut query = sqlx::query(&explain)
                .bind(small)
                .bind(units.clone())
                .bind("2026-01-15T00:00:00Z")
                .bind("2026-03-01T00:00:00Z")
                .bind("2026-03-01T00:00:00Z")
                .bind(None::<Uuid>);
            for value in values {
                query = match value {
                    drilldown::Value::Rank(rank) => query.bind(rank),
                    drilldown::Value::Text(text) => query.bind(text),
                    drilldown::Value::Id(id) => query.bind(id),
                    drilldown::Value::Count(count) => query.bind(count),
                };
            }
            let row = query
                .fetch_one(read.connection_for_tests())
                .await
                .unwrap_or_else(|error| panic!("{error}: {sql}"));
            assert_read_by_index(&row.get(0), sql, true);
        }
    }

    // The base set of the drill-down: one creation transition for each application (ADR 0021 A1).
    let (applications, creations, created): (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM applications), count(*), count(DISTINCT application_id)
         FROM stage_transitions WHERE from_stage_id IS NULL",
    )
    .fetch_one(read.connection_for_tests())
    .await
    .unwrap();
    assert_eq!((creations, created), (applications, applications));
    drop(read);
    pool.close().await;
    drop(database);
}

/// ADR 0021 A2: the rounding is implemented once per side, and both give the same text.
#[tokio::test]
async fn sql_and_rust_round_the_same_way() {
    let (database, pool) = database().await;
    let day = 86_400_i128;
    let mut cases = vec![
        (5, 1000),
        (-5, 1000),
        (4999, 1_000_000),
        (5001, 1_000_000),
        (-4999, 1_000_000),
        (1, 3),
        (2, 3),
        (300, 7),
        (0, 1),
        (1, 0),
        // The largest sums of the volume dataset: 200,000 durations of ten years each.
        (200_000 * 3_650 * day, 200_000 * day),
        (200_000 * 3_650 * day + 1, 2 * day),
    ];
    for half in [1_i128, 3, 12_345] {
        // Exactly a half of a hundredth, and one unit either side of it.
        for offset in [-1, 0, 1] {
            cases.push((half * 1000 + offset, 200_000));
            cases.push((-(half * 1000 + offset), 200_000));
        }
    }
    for (num, den) in cases {
        let sql: Option<String> =
            sqlx::query_scalar("SELECT veytor_round2($1::text::numeric, $2::text::numeric)")
                .bind(num.to_string())
                .bind(den.to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
        let rust = super::Decimal2::from_ratio(num, den).map(|value| value.to_string());
        assert_eq!(sql, rust, "{num} / {den}");
    }
    pool.close().await;
    drop(database);
}
