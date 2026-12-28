//! The lookups the ranking and re-score triggers make for each row written find their rows
//! through an index under a tenant's row-level security. Without one, a write reads every
//! application and audit row of the organization, and an import takes the square of its rows.

use ats_core::db;
use ats_core::testing::{self, TestDatabase};
use sqlx::PgPool;
use uuid::Uuid;

async fn plan(pool: &PgPool, organization: ats_core::ids::OrganizationId, sql: &str) -> String {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(organization.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    // The tables are empty: ask what the planner can use, not what it prefers for no rows.
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let lines: Vec<String> = sqlx::query_scalar(&format!("EXPLAIN (COSTS OFF) {sql}"))
        .bind(organization.as_uuid())
        .bind(Uuid::nil())
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    lines.join("\n")
}

#[tokio::test]
async fn the_triggers_of_a_row_write_find_their_rows_by_index() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (organization, _) = testing::create_organization(&pool, "lookups").await;

    let applications = plan(
        &pool,
        organization,
        "SELECT job_id FROM applications WHERE organization_id = $1 AND candidate_id = $2",
    )
    .await;
    assert!(
        applications.contains("applications_candidate_lookup_idx"),
        "{applications}"
    );

    let audit = plan(
        &pool,
        organization,
        "SELECT details FROM audit_logs
         WHERE organization_id = $1 AND business_unit_id = $2
           AND action = 'ai.failed_after_call'",
    )
    .await;
    assert!(audit.contains("audit_logs_failed_ai_call_idx"), "{audit}");
}
