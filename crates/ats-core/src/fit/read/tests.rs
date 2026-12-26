//! Verify a production read statement against PostgreSQL's plan, independent of timing.

use serde_json::Value;

use super::*;
use crate::db;
use crate::testing::{self, TestDatabase};

/// The most often the plan runs a node that reads `relation`, itself or through its inputs. A
/// scan can run once while a `Materialize` above it is read again for every outer row.
fn runs(plan: &Value, relation: &str) -> Option<f64> {
    let inputs = plan["Plans"].as_array().into_iter().flatten();
    let below = inputs
        .filter_map(|input| runs(input, relation))
        .reduce(f64::max);
    (below.is_some() || plan["Relation Name"] == relation).then(|| {
        let own = plan["Actual Loops"].as_f64().unwrap_or_default();
        below.map_or(own, |below| own.max(below))
    })
}

/// Row-level security keeps the subject of an audit row out of its index, so a plan that reads
/// the trail once per application reads all of it that often.
#[tokio::test]
async fn the_unexplained_statement_reads_the_audit_trail_once() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "explanation-plans").await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    sqlx::query(
        "INSERT INTO audit_logs (id, organization_id, business_unit_id, actor, action, subject,
             details, occurred_at)
         SELECT gen_random_uuid(), $1, $2, '{\"kind\":\"system\",\"id\":null}',
             'ai.failed_after_call',
             jsonb_build_object('kind', 'candidate', 'id', gen_random_uuid()), '{}', now()
         FROM generate_series(1, 20000)",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .execute(tx.conn())
    .await
    .unwrap();
    tx.commit().await.unwrap();
    testing::vacuum_all_visible(&pool, "audit_logs").await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    // `EXPLAIN` of a statement with bound values plans for those values. A pooled connection
    // switches to the generic plan of its prepared statement, so this prepares it too.
    let prepare = format!(
        "SET LOCAL plan_cache_mode = force_generic_plan;
         PREPARE unexplained (uuid, uuid, uuid[], bytea[], uuid[], float8, bigint) AS {}",
        tenant_sql(UNEXPLAINED)
    );
    sqlx::raw_sql(&prepare).execute(tx.conn()).await.unwrap();
    let explain = format!(
        "EXPLAIN (ANALYZE, FORMAT JSON) EXECUTE unexplained ('{}', '{}', {ids}, {hashes}, {ids}, 0, 500)",
        org.as_uuid(),
        unit.as_uuid(),
        ids = "array_fill(gen_random_uuid(), ARRAY[500])",
        hashes = "array_fill(sha256('x'), ARRAY[500])",
    );
    let plan: Value = sqlx::raw_sql(&explain)
        .fetch_one(tx.conn())
        .await
        .unwrap()
        .get(0);

    assert_eq!(runs(&plan[0]["Plan"], "audit_logs"), Some(1.0), "{plan:#}");
}
