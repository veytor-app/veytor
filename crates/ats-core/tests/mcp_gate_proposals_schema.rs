//! The storage of gate decision proposals (MCP spec §5.5): the `CHECK`s, the one pending proposal
//! per person, gate, and subject, the foreign keys within the organization, and row-level
//! security.

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::testing::{self, TestDatabase};

/// `$1` is the organization and `$2` the user. The unit is the organization's.
fn insert(status: &str, closed_at: &str, confirmed_at: &str, lifetime: &str) -> String {
    format!(
        "INSERT INTO mcp_gate_proposals (id, organization_id, business_unit_id, user_id, gate,
             subject_id, binding, decision, status, created_at, expires_at, closed_at,
             confirmed_at)
         SELECT gen_random_uuid(), $1, u.id, $2, 'job_approval', $1, '{{}}', 'approve',
             '{status}', t.at, t.at + interval '{lifetime}', {closed_at}, {confirmed_at}
         FROM business_units u, (SELECT timestamptz '2026-01-01 00:00:00+00' AS at) t
         WHERE u.organization_id = $1
         LIMIT 1"
    )
}

#[tokio::test]
async fn a_proposal_keeps_its_shape_and_stays_inside_its_organization() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, _) = testing::create_organization(&pool, "proposal-schema").await;
    let (other, _) = testing::create_organization(&pool, "proposal-schema-other").await;
    let role = OrgRole::Owner;
    let user = testing::insert_user(&pool, org, "owner@acme.example", role, None).await;
    let stranger = testing::insert_user(&pool, other, "owner@other.example", role, None).await;
    let pending = insert("pending", "NULL", "NULL", "1 hour");

    let mut tx = testing::tenant_tx(&pool, org).await;
    let inserted = testing::try_execute(&mut tx, &pending, org.as_uuid(), user.as_uuid()).await;
    assert_eq!(inserted, Ok(1));
    tx.commit().await.unwrap();

    for (statement, code) in [
        (pending.clone(), "23505"),
        (insert("pending", "t.at", "NULL", "1 hour"), "23514"),
        (insert("cancelled", "NULL", "NULL", "1 hour"), "23514"),
        (insert("confirmed", "t.at", "NULL", "1 hour"), "23514"),
        (insert("cancelled", "t.at", "t.at", "1 hour"), "23514"),
        (insert("cancelled", "t.at", "NULL", "2 hours"), "23514"),
        (insert("decided", "t.at", "NULL", "1 hour"), "23514"),
    ] {
        let mut tx = testing::tenant_tx(&pool, org).await;
        let error = testing::try_execute(&mut tx, &statement, org.as_uuid(), user.as_uuid())
            .await
            .expect_err("the row breaks a constraint");
        assert!(error.starts_with(code), "{statement}: {error}");
    }

    // A user of another organization.
    let mut tx = testing::tenant_tx(&pool, org).await;
    let cancelled = insert("cancelled", "t.at", "NULL", "1 hour");
    let error = testing::try_execute(&mut tx, &cancelled, org.as_uuid(), stranger.as_uuid())
        .await
        .expect_err("a foreign user");
    assert!(error.starts_with("23503"), "{error}");

    // Row-level security: another organization neither reads nor writes these rows.
    let delete = "DELETE FROM mcp_gate_proposals WHERE id <> $1 AND id <> $2";
    let mut tx = testing::tenant_tx(&pool, other).await;
    let changed = testing::try_execute(&mut tx, delete, org.as_uuid(), user.as_uuid()).await;
    assert_eq!(changed, Ok(0));
    let mut tx = testing::tenant_tx(&pool, org).await;
    let changed = testing::try_execute(&mut tx, delete, org.as_uuid(), user.as_uuid()).await;
    assert_eq!(changed, Ok(1));
}
