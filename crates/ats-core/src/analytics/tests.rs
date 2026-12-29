//! The read path's guarantees (ADR 0021 A1): a read-only snapshot, a statement ceiling, no
//! database clock, and plans that read by index.

use crate::repo::applications::Cursor;
use std::time::Duration;

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use super::{
    AnalyticsError, AnalyticsSnapshot, Dashboard, DashboardRequest, Period, dashboard, dashboards,
    drilldown, interviews, offers,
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
        feedback_sla_hours: super::DEFAULT_FEEDBACK_SLA_HOURS,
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
        include_str!("interviews.rs"),
        include_str!("offers.rs"),
        crate::scorecards::FEEDBACK_BY_JOB,
        crate::scorecards::FEEDBACK_LATENCY,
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
            "INSERT INTO job_openings (id, organization_id, business_unit_id, job_id, status, \
             created_at) SELECT md5($4 || 'o' || j || '.' || i)::uuid, $1, \
             md5($4 || 'unit')::uuid, md5($4 || j)::uuid, 'open', '2026-01-01Z' \
             FROM generate_series(1, $2) j, generate_series(1, $3) i",
            "INSERT INTO job_offers (id, organization_id, business_unit_id, job_id, \
             application_id, candidate_id, job_opening_id, status, contract_type, created_by, \
             created_at, updated_at, erased_at, approved_at, sent_at, expires_at, link_version, \
             answered_at, answer_proof) \
             SELECT gen_random_uuid(), $1, md5($4 || 'unit')::uuid, md5($4 || j)::uuid, \
             md5($4 || 'a' || j || '.' || i)::uuid, md5($4 || 'c' || j || '.' || i)::uuid, \
             md5($4 || 'o' || j || '.' || i)::uuid, 'declined', 'permanent', '{}', \
             '2026-02-02Z', '2026-02-02Z', '2026-02-02Z', '2026-02-03Z', '2026-02-04Z', \
             '2026-02-11Z', 1, \
             CASE WHEN i % 50 = 0 THEN timestamptz '2026-02-05Z' ELSE '2025-02-05Z' END, \
             'email_link' \
             FROM generate_series(1, $2) j, generate_series(1, $3) i",
            "INSERT INTO users (id, organization_id, email, display_name, org_role, status, \
             created_at) VALUES (md5($4 || 'user')::uuid, $1, 'plan@example.test', 'Plan', \
             'member', 'active', '2026-01-01Z')",
            "INSERT INTO scheduling_links (id, organization_id, business_unit_id, job_id, \
             application_id, candidate_id, stage_id, interviewer_user_id, duration_minutes, \
             status, expires_at, invitation_channel, invitation_delivery, created_by, \
             created_at, updated_at) \
             SELECT md5($4 || 'l' || j || '.' || i)::uuid, $1, md5($4 || 'unit')::uuid, \
             md5($4 || j)::uuid, md5($4 || 'a' || j || '.' || i)::uuid, \
             md5($4 || 'c' || j || '.' || i)::uuid, md5($4 || j || 'applied')::uuid, \
             md5($4 || 'user')::uuid, 30, 'completed', '2026-02-10Z', 'none', 'no_channel', \
             '{}', '2026-02-02Z', '2026-02-02Z' \
             FROM generate_series(1, $2) j, generate_series(1, $3) i",
            "INSERT INTO scheduled_events (id, organization_id, business_unit_id, job_id, \
             application_id, link_id, candidate_id, interviewer_user_id, provider, \
             provider_account_id, starts_at, ends_at, blocked_range, interviewer_time_zone, \
             status, cancel_reason, cancelled_at, calendar_sync, sync_operation, \
             reminder_channel, confirmation_delivery, booked_at) \
             SELECT gen_random_uuid(), $1, md5($4 || 'unit')::uuid, md5($4 || j)::uuid, \
             md5($4 || 'a' || j || '.' || i)::uuid, md5($4 || 'l' || j || '.' || i)::uuid, \
             md5($4 || 'c' || j || '.' || i)::uuid, md5($4 || 'user')::uuid, 'google', 'a', \
             '2026-02-06Z', '2026-02-06T00:30Z', \
             tstzrange('2026-02-06Z', '2026-02-06T00:30Z'), 'UTC', 'cancelled', 'staff', \
             '2026-02-05Z', 'pending', 'create', 'none', 'pending', '2026-02-03Z' \
             FROM generate_series(1, $2) j, generate_series(1, $3) i",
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
        "job_offers",
        "scheduling_links",
        "scheduled_events",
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
                && [
                    "stage_transitions",
                    "applications",
                    "candidates",
                    "job_offers",
                    "scheduling_links",
                    "scheduled_events",
                ]
                .contains(&relation)),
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
        .map(|(unit, _)| unit.as_uuid())
        .collect();
    let micros = |text: &str| text.parse::<jiff::Timestamp>().unwrap().as_microsecond();
    let as_of = micros("2026-03-01T00:00:00Z");

    // Each statement with the parameters it takes, and whether it reads the transitions.
    enum Binds {
        Cohort,
        Units,
        Period,
        AsOf,
        Organization,
        Sla,
    }
    let statements = [
        (dashboards::FUNNEL, Binds::Cohort, true),
        (dashboards::APPLICATIONS_PER_WEEK, Binds::Cohort, true),
        (dashboards::JOB_FUNNEL, Binds::Cohort, true),
        (dashboards::HIRES, Binds::Cohort, true),
        (dashboards::TIME_TO_HIRE, Binds::Cohort, true),
        (dashboards::TIME_TO_FILL, Binds::Cohort, false),
        (dashboards::HIRES_PER_WEEK, Binds::Cohort, true),
        (dashboards::JOBS, Binds::Cohort, true),
        (dashboards::SOURCES, Binds::Cohort, true),
        (dashboards::JOB_BOARDS, Binds::Cohort, true),
        (interviews::EVENTS, Binds::Period, false),
        (interviews::CANCELLED, Binds::Period, false),
        (interviews::LINK_TO_BOOKING, Binds::Period, false),
        (interviews::LINKS_EXPIRED, Binds::Period, false),
        (crate::scorecards::FEEDBACK_LATENCY, Binds::Period, false),
        (crate::scorecards::FEEDBACK_BY_JOB, Binds::Sla, false),
        (offers::FUNNEL, Binds::Period, false),
        (offers::OUTCOMES, Binds::Period, false),
        (offers::DECLINE_REASONS, Binds::Period, false),
        (offers::APPROVAL_TIME, Binds::Period, false),
        (offers::TIME_TO_ANSWER, Binds::Period, false),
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
            from: i64,
            as_of: i64,
        ) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
            query
                .bind(units.to_vec())
                .bind(from)
                .bind(as_of)
                .bind(as_of)
        }
        let query = match binds {
            Binds::Cohort => period(query, &units, micros("2026-01-15T00:00:00Z"), as_of).bind(job),
            Binds::Period => period(query, &units, micros("2026-01-15T00:00:00Z"), as_of),
            Binds::Units => query.bind(units.clone()),
            Binds::AsOf => query.bind(units.clone()).bind(as_of),
            Binds::Organization => query.bind(as_of),
            Binds::Sla => period(query, &units, micros("2026-01-15T00:00:00Z"), as_of).bind(48_i32),
        };
        let row = query
            .fetch_one(read.connection_for_tests())
            .await
            .unwrap_or_else(|error| panic!("{error}: {sql}"));
        let plan: Value = row.get(0);
        assert_read_by_index(&plan, sql, reads_transitions);
        if sql == offers::OUTCOMES {
            assert!(
                plan.to_string().contains("job_offers_analytics_idx"),
                "{plan:#}"
            );
        }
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
        let built = drilldown::statement(&selection, Some(cursor), 51);
        let sql = &built.sql;
        let explain = format!("EXPLAIN (FORMAT JSON) {sql}");
        let mut query = sqlx::query(&explain)
            .bind(small)
            .bind(units.clone())
            .bind(micros("2026-01-15T00:00:00Z"))
            .bind(as_of)
            .bind(as_of)
            .bind(None::<Uuid>);
        for value in built.values.clone() {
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
