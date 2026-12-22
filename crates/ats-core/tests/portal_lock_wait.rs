//! The tenant transaction of a portal operation bounds its wait for the candidate lock (ADR 0004
//! §1, §6), on a real PostgreSQL 17 database. Authentication shares the candidate lock, so a
//! concurrent holder of a shared lock lets it through and stops only the operation's exclusive
//! lock. No test sleeps: the holder keeps its lock until the operation has answered.
//!
//! - The operation gives up with `LockTimeout`, rolls back, and leaves its connection free.
//! - Once the holder commits, the same session opens its transaction again.
//! - Past the candidate lock, the transaction runs with the role's own lock timeout.
//! - A single-connection pool gives up the same way.

use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::db::{self, DbError};
use ats_core::ids::{CandidateId, OrganizationId, UserId};
use ats_core::portal::{PortalAccess, PortalPrincipal, sessions};
use ats_core::tenancy::TenantTx;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;

/// Far longer than the bound, so an unbounded wait fails the test instead of passing it.
const ANSWER_WITHIN: Duration = Duration::from_secs(5);

fn now() -> Timestamp {
    "2026-12-08T10:00:00Z".parse().unwrap()
}

struct SignedIn {
    organization_id: OrganizationId,
    candidate_id: CandidateId,
    principal: PortalPrincipal,
    clock: ManualClock,
}

async fn signed_in(pool: &PgPool) -> SignedIn {
    let (organization_id, unit) = testing::create_organization(pool, "lock-wait").await;
    let candidate_id = testing::insert_candidate(
        pool,
        organization_id,
        unit,
        UserId::new(),
        "Ana Example",
        "ana@example.com",
        now(),
    )
    .await;
    let (_, token) = testing::insert_portal_session(
        pool,
        organization_id,
        unit,
        candidate_id,
        "link@example.com",
        now(),
    )
    .await;
    let clock = ManualClock::new(now());
    let principal = sessions::authenticate(pool, &ats_core::testing::digest_keys(), &token, &clock)
        .await
        .expect("authenticate")
        .expect("a current session");
    SignedIn {
        organization_id,
        candidate_id,
        principal,
        clock,
    }
}

/// A concurrent reader of the candidate: it shares the lock authentication takes and blocks
/// the exclusive lock of a portal write.
async fn share_candidate(pool: &PgPool, signed_in: &SignedIn) -> TenantTx {
    let mut holder = testing::tenant_tx(pool, signed_in.organization_id).await;
    let locked = testing::try_execute(
        &mut holder,
        "SELECT 1 FROM candidates WHERE organization_id = $1 AND id = $2 FOR SHARE",
        signed_in.organization_id.as_uuid(),
        signed_in.candidate_id.as_uuid(),
    )
    .await
    .expect("share the candidate");
    assert_eq!(locked, 1);
    holder
}

async fn lock_timeout(pool: &PgPool) -> String {
    sqlx::query_scalar("SELECT current_setting('lock_timeout')")
        .fetch_one(pool)
        .await
        .expect("read lock_timeout")
}

async fn begin_within_bound(
    pool: &PgPool,
    signed_in: &SignedIn,
) -> Result<Option<TenantTx>, DbError> {
    tokio::time::timeout(
        ANSWER_WITHIN,
        signed_in
            .principal
            .begin(pool, PortalAccess::Write, &signed_in.clock),
    )
    .await
    .expect("the operation answers while the candidate is still locked")
}

#[tokio::test]
async fn a_portal_operation_gives_up_on_a_held_candidate_lock_and_can_retry() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let signed_in = signed_in(&pool).await;
    let role_lock_timeout = lock_timeout(&pool).await;

    let holder = share_candidate(&pool, &signed_in).await;
    let refused = begin_within_bound(&pool, &signed_in).await;
    assert!(matches!(refused, Err(DbError::LockTimeout)), "{refused:?}");
    holder.commit().await.expect("release the candidate");

    let mut tx = begin_within_bound(&pool, &signed_in)
        .await
        .expect("begin")
        .expect("the session is still current");
    // The helper binds UUIDs only, so the expected setting is part of the statement.
    let inside = testing::try_execute(
        &mut tx,
        &format!(
            "SELECT 1 WHERE current_setting('lock_timeout') = '{role_lock_timeout}' \
             AND $1::uuid IS NOT NULL AND $2::uuid IS NOT NULL"
        ),
        uuid::Uuid::nil(),
        uuid::Uuid::nil(),
    )
    .await;
    assert_eq!(
        inside,
        Ok(1),
        "past the candidate lock the operation runs with lock_timeout {role_lock_timeout}"
    );
    tx.commit().await.expect("commit");
}

#[tokio::test]
async fn a_single_connection_pool_gives_up_on_a_held_candidate_lock_and_frees_its_connection() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let mut single = test_db.settings();
    single.max_connections = 1;
    let single = db::connect(&single).await.expect("connect one connection");
    let signed_in = signed_in(&single).await;

    let holder = share_candidate(&pool, &signed_in).await;
    let refused = begin_within_bound(&single, &signed_in).await;
    assert!(matches!(refused, Err(DbError::LockTimeout)), "{refused:?}");
    // The only connection went back to the pool while the candidate is still locked.
    let free: i32 = tokio::time::timeout(
        ANSWER_WITHIN,
        sqlx::query_scalar("SELECT 1").fetch_one(&single),
    )
    .await
    .expect("the connection is free")
    .expect("query");
    assert_eq!(free, 1);
    holder.commit().await.expect("release the candidate");

    let tx = begin_within_bound(&single, &signed_in)
        .await
        .expect("begin")
        .expect("the session is still current");
    tx.commit().await.expect("commit");
}
