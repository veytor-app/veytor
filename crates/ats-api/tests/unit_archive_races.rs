//! Races between archiving a business unit and creating a candidate in it, in both forced
//! orders (spec §4 lock order: organization, then unit, then candidates; ADR 0007 §1).
//!
//! Each case holds one lock in a separate transaction and observes the requests waiting for
//! it through `pg_blocking_pids`, never a sleep. Both must finish without `40P01` and with a
//! defined outcome.

mod common;

use std::time::Duration;

use ats_core::testing;
use common::team::{self, Org};
use common::{AuthApp, TestResponse};
use serde_json::json;

/// A bound for requests that must finish once the held lock is released.
const FINISH: Duration = Duration::from_secs(10);

async fn create_candidate(app: &AuthApp, org: &Org, email: &str) -> TestResponse {
    common::call(
        &app.router,
        "POST",
        &format!("/v1/business-units/{}/candidates", org.unit),
        &org.owner_token,
        Some(json!({ "full_name": "Ana Souza", "email": email })),
    )
    .await
}

async fn archive(app: &AuthApp, org: &Org) -> TestResponse {
    common::call(
        &app.router,
        "POST",
        &format!("/v1/business-units/{}/archive", org.unit),
        &org.owner_token,
        None,
    )
    .await
}

/// The backend that waits for a lock of `pid`: the request that reached its lock.
async fn waiter_on(pool: &sqlx::PgPool, pid: i32) -> i32 {
    loop {
        let waiter: Option<i32> = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
        )
        .bind(pid)
        .fetch_one(pool)
        .await
        .expect("read lock waits");
        if let Some(waiter) = waiter {
            return waiter;
        }
        tokio::task::yield_now().await;
    }
}

/// A create that reached the unit row first: the archive waits for it, and the create then
/// inserts a candidate whose foreign keys take `FOR KEY SHARE` on the organization.
#[tokio::test]
async fn an_archive_started_after_a_creating_transaction_finishes_without_deadlock() {
    let app = AuthApp::new().await;
    let acme = team::org(&app, "acme").await;
    testing::create_business_unit(&app.pool, acme.id, "second").await;

    // Holds the insert of the candidate, which comes after the create's unit `FOR SHARE`.
    let mut holder = testing::tenant_tx(&app.pool, acme.id).await;
    testing::execute_plain(&mut holder, "LOCK TABLE candidates IN SHARE MODE").await;
    let holder_pid = testing::backend_pid(&mut holder).await;

    let creating = create_candidate(&app, &acme, "first@example.com");
    tokio::pin!(creating);
    tokio::select! {
        response = &mut creating => panic!("the create answered before waiting: {}", response.status),
        () = testing::until_someone_waits_on(&app.pool, holder_pid) => {}
    }
    let create_pid = waiter_on(&app.pool, holder_pid).await;

    // The archive takes the organization lock and then waits for the create's unit row.
    let archiving = archive(&app, &acme);
    tokio::pin!(archiving);
    tokio::select! {
        response = &mut archiving => panic!("the archive answered before waiting: {}", response.status),
        () = testing::until_someone_waits_on(&app.pool, create_pid) => {}
    }

    holder.commit().await.unwrap();
    let (created, archived) =
        tokio::time::timeout(FINISH, async { tokio::join!(creating, archiving) })
            .await
            .expect("both finish once the holder commits");
    assert_eq!(created.status, 201, "{}", created.text);
    assert_eq!(archived.status, 200, "{}", archived.text);
}

/// An archive that reached the unit row first: the create shares the holder's unit lock and
/// then inserts a candidate whose foreign keys take `FOR KEY SHARE` on the organization the
/// archive holds.
#[tokio::test]
async fn a_create_started_after_a_waiting_archive_finishes_without_deadlock() {
    let app = AuthApp::new().await;
    let acme = team::org(&app, "acme").await;
    testing::create_business_unit(&app.pool, acme.id, "second").await;

    // The create's first lock: the unit row `FOR SHARE`.
    let mut holder = testing::tenant_tx(&app.pool, acme.id).await;
    let locked = testing::try_execute(
        &mut holder,
        "SELECT 1 FROM business_units WHERE organization_id = $1 AND id = $2 FOR SHARE",
        acme.id.as_uuid(),
        acme.unit.as_uuid(),
    )
    .await
    .expect("lock the unit");
    assert_eq!(locked, 1);
    let holder_pid = testing::backend_pid(&mut holder).await;

    // The archive takes the organization lock, then waits for the unit row.
    let archiving = archive(&app, &acme);
    tokio::pin!(archiving);
    tokio::select! {
        response = &mut archiving => panic!("the archive answered before waiting: {}", response.status),
        () = testing::until_someone_waits_on(&app.pool, holder_pid) => {}
    }

    // The create shares the holder's unit lock, inserts, and finishes.
    let created = tokio::time::timeout(FINISH, create_candidate(&app, &acme, "first@example.com"))
        .await
        .expect("the create finishes while the holder keeps the unit row");
    assert_eq!(created.status, 201, "{}", created.text);

    holder.commit().await.unwrap();
    let archived = tokio::time::timeout(FINISH, archiving)
        .await
        .expect("the archive finishes once the holder commits");
    assert_eq!(archived.status, 200, "{}", archived.text);
}
