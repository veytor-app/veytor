//! A portal session that expired between authentication and the guarded handler is refused
//! before the handler asks for the candidate lock (ADR 0004 §1, §6), on a real PostgreSQL 17
//! database. The candidate stays write-locked by another connection until the answer: a
//! request that queued on the lock would end in `LockTimeout` instead of `Ok(None)`. No test
//! sleeps; the clock is manual.

use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::db;
use ats_core::ids::UserId;
use ats_core::portal::{PortalAccess, SESSION_ABSOLUTE_TIMEOUT, SESSION_IDLE_TIMEOUT, sessions};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;

const ANSWER_WITHIN: Duration = Duration::from_secs(5);

fn now() -> Timestamp {
    "2026-12-08T10:00:00Z".parse().unwrap()
}

async fn refused_while_candidate_is_write_locked(advance: Duration, access: PortalAccess) {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (organization_id, unit) = testing::create_organization(&pool, "expiry-first").await;
    let candidate_id = testing::insert_candidate(
        &pool,
        organization_id,
        unit,
        UserId::new(),
        "Ana Example",
        "ana@example.com",
        now(),
    )
    .await;
    let (_, token) = testing::insert_portal_session(
        &pool,
        organization_id,
        unit,
        candidate_id,
        "link@example.com",
        now(),
    )
    .await;
    let clock = ManualClock::new(now());
    let principal =
        sessions::authenticate(&pool, &ats_core::testing::digest_keys(), &token, &clock)
            .await
            .expect("authenticate")
            .expect("a current session");

    // Another connection holds the write lock on the candidate row.
    let mut holder = testing::tenant_tx(&pool, organization_id).await;
    let locked = testing::try_execute(
        &mut holder,
        "SELECT 1 FROM candidates WHERE organization_id = $1 AND id = $2 FOR UPDATE",
        organization_id.as_uuid(),
        candidate_id.as_uuid(),
    )
    .await
    .expect("lock the candidate");
    assert_eq!(locked, 1);

    clock.advance(advance);
    let answer = tokio::time::timeout(ANSWER_WITHIN, principal.begin(&pool, access, &clock))
        .await
        .expect("the guarded handler answers while the candidate is still locked");
    assert!(
        matches!(answer, Ok(None)),
        "an expired session is refused without waiting for the lock: {:?}",
        answer.map(|tx| tx.is_some())
    );

    // The holder kept its lock throughout: the refusal did not depend on it being released.
    let held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_locks WHERE locktype = 'transactionid' AND granted",
    )
    .fetch_one(&pool)
    .await
    .expect("read pg_locks");
    assert!(held >= 1);
    holder.commit().await.expect("release the candidate");
}

#[tokio::test]
async fn an_idle_expired_session_is_refused_before_a_write_lock() {
    refused_while_candidate_is_write_locked(SESSION_IDLE_TIMEOUT, PortalAccess::Write).await;
}

#[tokio::test]
async fn an_idle_expired_session_is_refused_before_a_read_lock() {
    refused_while_candidate_is_write_locked(SESSION_IDLE_TIMEOUT, PortalAccess::Read).await;
}

#[tokio::test]
async fn an_absolutely_expired_session_is_refused_before_the_lock() {
    refused_while_candidate_is_write_locked(SESSION_ABSOLUTE_TIMEOUT, PortalAccess::Write).await;
}
