//! Session revocation (ADR 0003 §2 amendment, ADR 0014 A1) on a real
//! PostgreSQL 17 database: revoked readers on a skewed clock, extension never
//! reviving a revoked session, the `FOR KEY SHARE` holder that neither the
//! extractor nor the purge waits on, writers committing on a live session,
//! and the authorization advisory lock ordering against a shared holder.
//! No test sleeps: lock waits are observed with `pg_blocking_pids` channels
//! and timeouts only bound a wrong lock mode into a failure.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::auth::bootstrap::{BootstrapInput, Bootstrapped, bootstrap};
use ats_core::auth::password::Argon2Passwords;
use ats_core::auth::sessions::{self, Extension};
use ats_core::auth::{OrgRole, SessionSettings, UserStatus};
use ats_core::db;
use ats_core::repo;
use ats_core::secret::Secret;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;

const SLUG: &str = "acme";
const EMAIL: &str = "owner@example.com";
const PASSWORD: &str = "correct horse battery staple";

fn now() -> Timestamp {
    "2026-11-30T10:00:00Z".parse().unwrap()
}

fn skewed(by_minutes: i64) -> Timestamp {
    Timestamp::from_microsecond(now().as_microsecond() + by_minutes * 60_000_000).unwrap()
}

async fn setup() -> (TestDatabase, PgPool, Bootstrapped) {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let created = bootstrap(
        &pool,
        Arc::new(Argon2Passwords::new()),
        BootstrapInput {
            org_slug: SLUG.to_owned(),
            org_name: "Acme".to_owned(),
            country: "US".to_owned(),
            owner_email: EMAIL.to_owned(),
            owner_name: "Owner".to_owned(),
            password: Secret::new(PASSWORD.to_owned()),
        },
        now(),
    )
    .await
    .expect("bootstrap");
    (test_db, pool, created)
}

/// The sessions of the owner that remain in the table.
async fn session_rows(pool: &PgPool, created: &Bootstrapped) -> Vec<String> {
    testing::snapshot(pool, "sessions")
        .await
        .into_iter()
        .filter(|row| row.contains(&created.owner_id.to_string()))
        .collect()
}

///_bounded join: a wrong lock mode that waits forever fails instead of hanging.
async fn bounded<T>(task: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("the racing transaction must not wait forever")
        .expect("the racing transaction panicked")
}

#[tokio::test]
async fn revoked_sessions_are_absent_on_a_skewed_clock_and_extension_never_revives_them() {
    let (_db, pool, created) = setup().await;
    // A second pool stands in for the reader instance.
    let reader_pool = db::connect(&_db.settings()).await.expect("connect reader");
    let token =
        testing::insert_session(&pool, created.organization_id, created.owner_id, now()).await;
    let principal = sessions::resolve(&reader_pool, &token, now())
        .await
        .unwrap()
        .expect("the live session resolves");
    let idle_before = {
        let mut tx = testing::tenant_tx(&reader_pool, created.organization_id).await;
        let times = repo::sessions::lock_times(&mut tx, principal.session_id)
            .await
            .unwrap()
            .expect("the session row");
        assert!(times.revoked_at.is_none());
        let idle = times.idle_expires_at;
        tx.commit().await.unwrap();
        idle
    };

    // The revoking writer, on the writer pool, under the authorization lock.
    let mut tx = testing::tenant_tx(&pool, created.organization_id).await;
    repo::authorization::lock_user(&mut tx, created.owner_id)
        .await
        .unwrap();
    assert_eq!(
        repo::sessions::revoke_for_user(&mut tx, created.owner_id, None, now())
            .await
            .unwrap(),
        1
    );
    // A second revocation of the same session revokes nothing new.
    assert_eq!(
        repo::sessions::revoke_for_user(&mut tx, created.owner_id, None, now())
            .await
            .unwrap(),
        0
    );
    tx.commit().await.unwrap();

    // Every reader on the skewed clock answers as for an absent session.
    for at in [skewed(-10), skewed(10)] {
        assert!(
            sessions::resolve(&reader_pool, &token, at)
                .await
                .unwrap()
                .is_none(),
            "resolve at {at} must reject the revoked session"
        );
    }
    let clock = ManualClock::new(skewed(-10));
    assert_eq!(
        sessions::extend_guarded(
            &reader_pool,
            &principal,
            &clock,
            &SessionSettings::default(),
            Duration::from_secs(5),
        )
        .await
        .unwrap(),
        Extension::Expired
    );
    {
        let mut tx = testing::tenant_tx(&reader_pool, created.organization_id).await;
        let times = repo::sessions::share_times(&mut tx, principal.session_id)
            .await
            .unwrap()
            .expect("the revoked row stays");
        assert_eq!(times.revoked_at, Some(now()));
        // Extension writes nothing to a revoked row and never clears the flag.
        repo::sessions::extend_forward(&mut tx, principal.session_id, skewed(30), skewed(120))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = testing::tenant_tx(&reader_pool, created.organization_id).await;
        let times = repo::sessions::lock_times(&mut tx, principal.session_id)
            .await
            .unwrap()
            .expect("the revoked row stays");
        assert_eq!(
            times.revoked_at,
            Some(now()),
            "extension revived the session"
        );
        assert_eq!(
            times.idle_expires_at, idle_before,
            "extension moved the expiry"
        );
        tx.commit().await.unwrap();
    }
    // The authenticating reader also rejects it, and deletes the eligible row.
    assert!(
        sessions::authenticate(
            &reader_pool,
            &token,
            skewed(-10),
            &SessionSettings::default()
        )
        .await
        .unwrap()
        .is_none()
    );
    assert!(
        session_rows(&reader_pool, &created).await.is_empty(),
        "the revoked row was deleted by the authenticating reader"
    );
    reader_pool.close().await;
    pool.close().await;
}

#[tokio::test]
async fn revoking_writers_commit_on_sessions_whose_idle_expiry_is_still_in_the_future() {
    let (_db, pool, created) = setup().await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        let token =
            testing::insert_session(&pool, created.organization_id, created.owner_id, now()).await;
        ids.push(
            sessions::resolve(&pool, &token, now())
                .await
                .unwrap()
                .expect("live session")
                .session_id,
        );
    }
    // Push every idle expiry onto its absolute expiry (idle == absolute, still
    // in the future): revocation must keep the CHECK holding.
    let mut raw = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *raw)
        .await
        .unwrap();
    sqlx::query("UPDATE sessions SET idle_expires_at = absolute_expires_at WHERE user_id = $1")
        .bind(created.owner_id.as_uuid())
        .execute(&mut *raw)
        .await
        .unwrap();
    raw.commit().await.unwrap();

    // Sign-out revokes one; a password change revokes the others but its own.
    let mut tx = testing::tenant_tx(&pool, created.organization_id).await;
    repo::authorization::lock_user(&mut tx, created.owner_id)
        .await
        .unwrap();
    assert!(
        repo::sessions::revoke(&mut tx, ids[0], now())
            .await
            .unwrap()
    );
    assert_eq!(
        repo::sessions::revoke_for_user(&mut tx, created.owner_id, Some(ids[1]), now())
            .await
            .unwrap(),
        1,
        "only the third session was still live besides the kept one"
    );
    tx.commit().await.unwrap();

    let violations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sessions WHERE idle_expires_at > absolute_expires_at",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(violations, 0, "the expiry CHECK must keep holding");
    assert_eq!(
        session_rows(&pool, &created).await.len(),
        3,
        "rows stay for the purge"
    );
    pool.close().await;
}

#[tokio::test]
async fn a_key_share_holder_delays_neither_the_extractor_nor_the_purge() {
    let (_db, pool, created) = setup().await;
    let revoked_token =
        testing::insert_session(&pool, created.organization_id, created.owner_id, now()).await;
    let expired_token =
        testing::insert_session(&pool, created.organization_id, created.owner_id, now()).await;
    let mut tx = testing::tenant_tx(&pool, created.organization_id).await;
    repo::sessions::revoke_for_user(&mut tx, created.owner_id, None, now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // Expire the second session without revoking it, to isolate the expired path.
    let mut raw = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *raw)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE sessions SET revoked_at = NULL, idle_expires_at = to_timestamp($2::float8 / 1000000) WHERE token_hash = $1",
    )
    .bind(&expired_token.hash()[..])
    .bind(skewed(-1).as_microsecond())
    .execute(&mut *raw)
    .await
    .unwrap();
    raw.commit().await.unwrap();

    // Hold both rows FOR KEY SHARE, as an erasure's authorization does.
    let mut raw = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *raw)
        .await
        .unwrap();
    let held: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT id FROM sessions WHERE user_id = $1 FOR KEY SHARE")
            .bind(created.owner_id.as_uuid())
            .fetch_all(&mut *raw)
            .await
            .unwrap();
    assert_eq!(held.len(), 2);

    let authenticating = tokio::spawn({
        let pool = pool.clone();
        let revoked_token = revoked_token.clone();
        async move {
            sessions::authenticate(&pool, &revoked_token, now(), &SessionSettings::default())
                .await
                .unwrap()
        }
    });
    assert!(
        bounded(authenticating).await.is_none(),
        "the extractor answers 401 without waiting on the held row"
    );
    let purging = tokio::spawn({
        let pool = pool.clone();
        async move { sessions::purge_expired(&pool, now()).await.unwrap() }
    });
    assert_eq!(bounded(purging).await, 0, "the purge skips held rows");
    assert_eq!(
        session_rows(&pool, &created).await.len(),
        2,
        "held rows survive (a FOR NO KEY UPDATE delete would have taken them)"
    );

    raw.commit().await.unwrap();
    assert_eq!(
        sessions::purge_expired(&pool, now()).await.unwrap(),
        2,
        "a later pass deletes the released rows"
    );
    assert!(session_rows(&pool, &created).await.is_empty());
    pool.close().await;
}

#[tokio::test]
async fn a_deactivation_waits_for_a_shared_holder_and_commits_before_a_later_final_phase() {
    let (_db, pool, created) = setup().await;
    let order = Arc::new(AtomicUsize::new(0));
    let org = created.organization_id;
    let user = created.owner_id;

    // The final phase already holding the shared lock, then the org row.
    let mut holder = testing::tenant_tx(&pool, org).await;
    repo::authorization::share_user(&mut holder, user)
        .await
        .unwrap();
    assert!(repo::organizations::key_share(&mut holder).await.unwrap());
    let holder_pid = testing::backend_pid(&mut holder).await;

    // The deactivation writer: authorization lock first, then the org row.
    let (pid_tx, pid_rx) = tokio::sync::oneshot::channel();
    let writer = tokio::spawn({
        let pool = pool.clone();
        let order = order.clone();
        async move {
            let mut tx = testing::tenant_tx(&pool, org).await;
            let _ = pid_tx.send(testing::backend_pid(&mut tx).await);
            repo::authorization::lock_user(&mut tx, user).await.unwrap();
            repo::organizations::lock(&mut tx).await.unwrap();
            repo::users::set_status(&mut tx, user, UserStatus::Deactivated)
                .await
                .unwrap();
            repo::sessions::revoke_for_user(&mut tx, user, None, now())
                .await
                .unwrap();
            tx.commit().await.unwrap();
            order.fetch_add(1, Ordering::SeqCst)
        }
    });
    let writer_pid = pid_rx.await.unwrap();
    testing::until_waiters_on(&pool, holder_pid, 1).await;

    // A later final phase queues behind the waiting writer.
    let later = tokio::spawn({
        let pool = pool.clone();
        let order = order.clone();
        async move {
            let mut tx = testing::tenant_tx(&pool, org).await;
            repo::authorization::share_user(&mut tx, user)
                .await
                .unwrap();
            let seq = order.fetch_add(1, Ordering::SeqCst);
            let standing = repo::users::get(&mut tx, user)
                .await
                .unwrap()
                .expect("the user");
            tx.commit().await.unwrap();
            (seq, standing.status)
        }
    });
    testing::until_waiters_on(&pool, writer_pid, 1).await;

    holder.commit().await.unwrap();
    let writer_seq = bounded(writer).await;
    let (later_seq, status) = bounded(later).await;
    assert!(
        writer_seq < later_seq,
        "the deactivation commits before the later final phase proceeds"
    );
    assert_eq!(status, UserStatus::Deactivated);
    pool.close().await;
}

#[tokio::test]
async fn a_role_change_and_a_shared_holder_do_not_deadlock_in_either_order() {
    let (_db, pool, created) = setup().await;
    let org = created.organization_id;
    let user = created.owner_id;

    // Shared holder first: the role change waits, then applies after its commit.
    let mut holder = testing::tenant_tx(&pool, org).await;
    repo::authorization::share_user(&mut holder, user)
        .await
        .unwrap();
    assert!(repo::organizations::key_share(&mut holder).await.unwrap());
    let holder_pid = testing::backend_pid(&mut holder).await;
    let change = tokio::spawn({
        let pool = pool.clone();
        async move {
            let mut tx = testing::tenant_tx(&pool, org).await;
            repo::authorization::lock_user(&mut tx, user).await.unwrap();
            repo::organizations::lock(&mut tx).await.unwrap();
            repo::users::update(&mut tx, user, "Owner", OrgRole::Admin)
                .await
                .unwrap()
                .expect("the user");
            tx.commit().await.unwrap();
        }
    });
    testing::until_waiters_on(&pool, holder_pid, 1).await;
    holder.commit().await.unwrap();
    bounded(change).await;

    // Exclusive writer first: the shared holder waits, then sees the new role.
    let mut writer = testing::tenant_tx(&pool, org).await;
    repo::authorization::lock_user(&mut writer, user)
        .await
        .unwrap();
    repo::organizations::lock(&mut writer).await.unwrap();
    repo::users::update(&mut writer, user, "Owner", OrgRole::Owner)
        .await
        .unwrap()
        .expect("the user");
    let writer_pid = testing::backend_pid(&mut writer).await;
    let phase = tokio::spawn({
        let pool = pool.clone();
        async move {
            let mut tx = testing::tenant_tx(&pool, org).await;
            repo::authorization::share_user(&mut tx, user)
                .await
                .unwrap();
            assert!(repo::organizations::key_share(&mut tx).await.unwrap());
            let role = repo::users::get(&mut tx, user)
                .await
                .unwrap()
                .expect("the user")
                .org_role;
            tx.commit().await.unwrap();
            role
        }
    });
    testing::until_waiters_on(&pool, writer_pid, 1).await;
    writer.commit().await.unwrap();
    assert_eq!(bounded(phase).await, OrgRole::Owner);
    pool.close().await;
}
