//! The lookups the ranking and re-score triggers make for each row written find their rows
//! through an index under a tenant's row-level security. Without one, a write reads every
//! application and audit row of the organization, and an import takes the square of its rows.
//!
//! The test writes as a tenant and counts the rows the write reads, triggers included.

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgConnection;

/// The most rows one write of one candidate may read of a table.
const FEW: i64 = 20;

/// The rows of `table` that this transaction has read so far.
async fn read_rows(tx: &mut PgConnection, table: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT (seq_tup_read + coalesce(idx_tup_fetch, 0))::bigint
         FROM pg_stat_xact_user_tables WHERE relname = $1",
    )
    .bind(table)
    .fetch_one(tx)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_triggers_of_a_row_write_find_their_rows_by_index() {
    a_row_write_reads_few_rows(100).await;
}

/// The planner's choice of an index for the state rows depends on how many there are.
#[tokio::test]
async fn the_triggers_of_a_row_write_find_their_rows_by_index_among_more_rows() {
    a_row_write_reads_few_rows(500).await;
}

/// Writes one candidate's rows beside `others` applications and audit rows of the organization.
async fn a_row_write_reads_few_rows(others: i64) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (organization, unit) = testing::create_organization(&pool, "lookups").await;
    let owner =
        testing::insert_user(&pool, organization, "o@lookups.test", OrgRole::Owner, None).await;
    let at: Timestamp = "2026-01-10T00:00:00Z".parse().unwrap();
    let candidate =
        testing::insert_candidate(&pool, organization, unit, owner, "Ada", "ada@x.test", at).await;
    testing::pipeline::insert_application(&pool, organization, unit, candidate, owner, at).await;
    // A second job, for the application the test adds.
    let bo =
        testing::insert_candidate(&pool, organization, unit, owner, "Bo", "bo@x.test", at).await;
    let second =
        testing::pipeline::insert_application(&pool, organization, unit, bo, owner, at).await;
    let org = organization.as_uuid();
    let ada = candidate.as_uuid();
    // Other candidates with an application each, and audit rows of another action.
    for n in 0..others {
        let email = format!("{n}@x.test");
        testing::insert_candidate(&pool, organization, unit, owner, "Other", &email, at).await;
    }
    for sql in [
        format!(
            "INSERT INTO applications SELECT (jsonb_populate_record(a, jsonb_build_object(
                 'id', gen_random_uuid(), 'candidate_id', c.id))).*
             FROM applications a, candidates c
             WHERE a.organization_id = '{org}' AND a.candidate_id = '{ada}' AND c.id <> '{ada}'"
        ),
        format!(
            "INSERT INTO audit_logs
                 (id, organization_id, business_unit_id, actor, action, subject, details,
                  occurred_at)
             SELECT gen_random_uuid(), '{org}', '{}', '{{\"kind\": \"system\"}}', 'candidate.updated',
                    '{{\"kind\": \"candidate\", \"id\": \"{ada}\"}}', '{{}}',
                    now()
             FROM generate_series(1, {others})",
            unit.as_uuid()
        ),
    ] {
        testing::system_execute(&pool, &sql).await;
    }

    // Without statistics the planner cannot tell two indexes apart. A database in use has them.
    // The tables a write fills have none yet: an import fills an organization before anything
    // analyzes it.
    for table in ["candidates", "audit_logs"] {
        testing::system_execute(&pool, &format!("ANALYZE {table}")).await;
    }

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(organization.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    // The tables are small: ask what the planner can use, not what it prefers for few rows.
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let writes = [
        // The ranking refresh: the candidate's applications and their failed AI calls. The
        // statement itself reads no application.
        (
            "a new application",
            format!(
                "INSERT INTO applications
                     (id, organization_id, business_unit_id, job_id, candidate_id,
                      current_stage_id, stage_entered_at, source, created_by, created_at,
                      updated_at)
                 VALUES (gen_random_uuid(), '{org}', '{}', '{}', '{ada}', '{}', now(), 'staff',
                         jsonb_build_object('kind', 'user', 'id', '{}'), now(), now())",
                unit.as_uuid(),
                second.job_id,
                second.applied_stage_id,
                owner.as_uuid()
            ),
        ),
        // The re-score invalidation and the ranking refresh of a new address.
        (
            "a new address",
            format!("UPDATE candidates SET email = 'new@x.test' WHERE id = '{ada}'"),
        ),
    ];
    for (write, sql) in writes {
        let tables = ["applications", "application_ranking_states", "audit_logs"];
        let mut before = Vec::new();
        for table in tables {
            before.push(read_rows(&mut tx, table).await);
        }
        sqlx::query(&sql).execute(&mut *tx).await.unwrap();
        for (table, before) in tables.into_iter().zip(before) {
            let read = read_rows(&mut tx, table).await - before;
            assert!(read <= FEW, "{write} read {read} rows of {table}");
        }
    }
}
