//! The calendar connection tables (ATS-012) on a real PostgreSQL 17 database, as a role that
//! cannot bypass row-level security: the tenant filter of every query, and the daily cleanup of
//! authorization requests.

use ats_core::auth::{OrgRole, cleanup, sessions};
use ats_core::db;
use ats_core::ids::{CalendarConnectionId, OrganizationId, SessionId, UserId};
use ats_core::repo;
use ats_core::repo::calendar_connections::{GrantRow, NewRequest};
use ats_core::scheduling::calendar::{ProviderKind, ReconnectReason};
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

const GOOGLE: ProviderKind = ProviderKind::Google;

fn now() -> Timestamp {
    "2027-03-01T12:00:00Z".parse().expect("an instant")
}

async fn migrated(test_db: &TestDatabase) -> PgPool {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    pool
}

struct Owner {
    organization: OrganizationId,
    user: UserId,
    session: SessionId,
}

async fn owner(pool: &PgPool, slug: &str) -> Owner {
    let (organization, _) = testing::create_organization(pool, slug).await;
    let email = format!("{slug}@example.com");
    let user = testing::insert_user(pool, organization, &email, OrgRole::Owner, None).await;
    let token = testing::insert_session(pool, organization, user, now()).await;
    let (principal, _) = sessions::resolve(pool, &token, now())
        .await
        .expect("resolve")
        .expect("a live session");
    Owner {
        organization,
        user,
        session: principal.session_id(),
    }
}

fn request(owner: &Owner, lookup: u8, expires_at: Timestamp) -> NewRequest {
    NewRequest {
        id: Uuid::new_v4(),
        user_id: owner.user,
        session_id: owner.session,
        provider: GOOGLE,
        lookup_key: [lookup; 32],
        code_verifier: vec![lookup; 40],
        connection_revision: None,
        created_at: expires_at - SignedDuration::from_mins(10),
        expires_at,
    }
}

/// REL-01: with row-level security open, only the queries' own filters keep another
/// organization's rows out.
#[tokio::test]
async fn every_calendar_connection_query_filters_on_the_organization() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let ours = owner(&pool, "org-a").await;
    let other = owner(&pool, "org-b").await;
    let expires_at = now() + SignedDuration::from_mins(10);
    let theirs = request(&other, 2, expires_at);
    let connection = CalendarConnectionId::new();
    let grant = GrantRow {
        account_email: Some("b@example.com"),
        refresh_token: &[1; 40],
        granted_scopes: &[],
    };

    let mut tx = testing::tenant_tx(&pool, other.organization).await;
    repo::calendar_connections::insert_request(&mut tx, &theirs)
        .await
        .unwrap();
    let inserted = repo::calendar_connections::insert(
        &mut tx,
        connection,
        other.user,
        GOOGLE,
        "account",
        &grant,
        now(),
    )
    .await
    .unwrap();
    assert!(inserted);
    tx.commit().await.unwrap();
    let rows = || async {
        (
            testing::snapshot(&pool, "calendar_connections").await,
            testing::snapshot(&pool, "calendar_oauth_requests").await,
        )
    };
    let before = rows().await;

    let mut tx = testing::tenant_tx_without_row_level_security(&pool, ours.organization).await;
    let standing = repo::calendar_connections::standing(&mut tx, other.user).await;
    assert!(standing.unwrap().is_none());
    let locked =
        repo::calendar_connections::lock_request(&mut tx, &theirs.lookup_key, other.user).await;
    assert!(locked.unwrap().is_none());
    repo::calendar_connections::use_request(&mut tx, theirs.id, now())
        .await
        .unwrap();
    let stands = repo::calendar_connections::request_stands(&mut tx, theirs.id).await;
    assert!(!stands.unwrap());
    repo::calendar_connections::delete_requests(&mut tx, other.user)
        .await
        .unwrap();
    let got = repo::calendar_connections::get(&mut tx, other.user).await;
    assert!(got.unwrap().is_none());
    let locked = repo::calendar_connections::lock(&mut tx, other.user).await;
    assert!(locked.unwrap().is_none());
    let held =
        repo::calendar_connections::held_by_another(&mut tx, ours.user, GOOGLE, "account").await;
    assert!(!held.unwrap());
    repo::calendar_connections::reconnect(&mut tx, connection, &grant, now())
        .await
        .unwrap();
    let rotated =
        repo::calendar_connections::rotate_token(&mut tx, connection, 1, 1, &[3; 40], now()).await;
    assert!(!rotated.unwrap());
    let marked = repo::calendar_connections::set_needs_reconnect(
        &mut tx,
        connection,
        1,
        1,
        ReconnectReason::TokenRevoked,
        now(),
    )
    .await;
    assert!(!marked.unwrap());
    repo::calendar_connections::lock_grant_events(
        &mut tx,
        Some(connection),
        ours.user,
        GOOGLE,
        "account",
    )
    .await
    .unwrap();
    repo::calendar_connections::delete(&mut tx, connection)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(rows().await, before);
    let ran = testing::recorded_queries();
    for query in repo::calendar_connections::QUERIES {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
        // An insert has no filter: it writes the transaction's organization, bound as `$1`.
        assert!(
            query.contains("/*tenant*/") || query.starts_with("INSERT") && query.contains("$1"),
            "no tenant filter:\n{query}"
        );
    }
}

#[tokio::test]
async fn the_daily_cleanup_deletes_expired_authorization_requests_and_keeps_live_ones() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let caller = owner(&pool, "org-a").await;
    let expired = request(&caller, 1, now());
    let live = request(&caller, 2, now() + SignedDuration::from_secs(1));
    let mut tx = testing::tenant_tx(&pool, caller.organization).await;
    for stored in [&expired, &live] {
        repo::calendar_connections::insert_request(&mut tx, stored)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();

    let report = cleanup::purge_expired(&pool, now()).await.expect("purge");

    assert_eq!(report.calendar_requests, 1);
    let rows = testing::snapshot(&pool, "calendar_oauth_requests").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].contains(&live.id.to_string()));
}
