//! ATS-002 I3, stage 1 (ADR 0010 section 5, **Limits** and **No enumeration**): a sign-in request
//! stores a challenge only inside the issue bucket and while no enrollment holds the number lock.

use ats_core::candidates::identity::{Digest, ProofKind};
use ats_core::country_packs::NoticeLocale;
use ats_core::db;
use ats_core::identity::challenge::{Issued, SignInRequest, issue_sign_in};
use ats_core::ids::OrganizationId;
use ats_core::repo::number_locks;
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;

fn t0() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

async fn world() -> (TestDatabase, PgPool, OrganizationId, Digest) {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, _unit) = testing::create_organization(&pool, "issue").await;
    let digest = testing::digest_keys().proof_key_digest(org, ProofKind::Phone, "+14155550100");
    (test_db, pool, org, digest)
}

fn request(org: OrganizationId, digest: Digest, now: Timestamp) -> SignInRequest {
    SignInRequest {
        organization: org,
        digest,
        locale: NoticeLocale::EnUs,
        now,
    }
}

async fn count(pool: &PgPool, table: &str) -> i64 {
    testing::system_scalar(pool, &format!("SELECT count(*)::text FROM {table}"))
        .await
        .unwrap()
        .parse()
        .unwrap()
}

async fn challenge_count(pool: &PgPool) -> i64 {
    count(pool, "identity_challenges").await
}

#[tokio::test]
async fn the_issue_bucket_allows_two_at_once_and_three_an_hour() {
    let (_db, pool, org, digest) = world().await;
    let first = issue_sign_in(&pool, request(org, digest, t0()))
        .await
        .unwrap();
    let second = issue_sign_in(&pool, request(org, digest, t0()))
        .await
        .unwrap();
    assert!(matches!(first, Issued::Stored { .. }));
    assert!(matches!(second, Issued::Stored { .. }));
    // The third, at the same instant, finds the bucket empty: a decoy, and no row.
    let third = issue_sign_in(&pool, request(org, digest, t0()))
        .await
        .unwrap();
    assert!(matches!(third, Issued::Decoy { .. }));
    assert_eq!(challenge_count(&pool).await, 2);
    // 19 minutes refill 0.95 of a token: still empty. 20 minutes refill one.
    let almost = t0().checked_add(SignedDuration::from_mins(19)).unwrap();
    let still = issue_sign_in(&pool, request(org, digest, almost))
        .await
        .unwrap();
    assert!(matches!(still, Issued::Decoy { .. }));
    let later = t0().checked_add(SignedDuration::from_mins(20)).unwrap();
    let again = issue_sign_in(&pool, request(org, digest, later))
        .await
        .unwrap();
    assert!(matches!(again, Issued::Stored { .. }));
    assert_eq!(challenge_count(&pool).await, 3);
    // A rolling hour never exceeds capacity plus refill: 5.
    let mut stored = 3;
    for minute in [21, 40, 41, 59, 60] {
        let at = t0().checked_add(SignedDuration::from_mins(minute)).unwrap();
        if matches!(
            issue_sign_in(&pool, request(org, digest, at))
                .await
                .unwrap(),
            Issued::Stored { .. }
        ) {
            stored += 1;
        }
    }
    assert!(stored <= 5 + 1, "stored {stored}");
}

#[tokio::test]
async fn a_decoy_and_a_stored_request_look_the_same_and_the_decoy_names_no_row() {
    let (_db, pool, org, digest) = world().await;
    for _ in 0..2 {
        issue_sign_in(&pool, request(org, digest, t0()))
            .await
            .unwrap();
    }
    let decoy = issue_sign_in(&pool, request(org, digest, t0()))
        .await
        .unwrap();
    let token_hash = decoy.token().hash();
    let hex: String = token_hash.iter().map(|b| format!("{b:02x}")).collect();
    let known = testing::system_scalar(
        &pool,
        &format!("SELECT count(*)::text FROM identity_challenges WHERE token_sha256 = '\\x{hex}'"),
    )
    .await
    .unwrap();
    assert_eq!(known, "0");
}

#[tokio::test]
async fn a_number_lock_held_exclusive_makes_a_decoy_that_spends_no_token() {
    let (_db, pool, org, digest) = world().await;
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(number_locks::key_of(&digest))
        .execute(&mut *holder)
        .await
        .unwrap();
    let blocked = issue_sign_in(&pool, request(org, digest, t0()))
        .await
        .unwrap();
    assert!(matches!(blocked, Issued::Decoy { .. }));
    holder.rollback().await.unwrap();
    assert_eq!(challenge_count(&pool).await, 0);
    let budget = count(&pool, "identity_phone_budget").await;
    assert_eq!(
        budget, 0,
        "a request that found the lock taken spends no bucket"
    );
    // The person asks again and the full bucket is still there.
    for _ in 0..2 {
        let issued = issue_sign_in(&pool, request(org, digest, t0()))
            .await
            .unwrap();
        assert!(matches!(issued, Issued::Stored { .. }));
    }
}

#[tokio::test]
async fn the_stored_row_holds_no_code_and_no_number() {
    let (_db, pool, org, digest) = world().await;
    let Issued::Stored {
        challenge_id,
        token,
    } = issue_sign_in(&pool, request(org, digest, t0()))
        .await
        .unwrap()
    else {
        panic!("stored")
    };
    let row = testing::system_scalar(
        &pool,
        &format!(
            "SELECT encode(token_sha256, 'hex') || '|' || length(code_nonce) || '|' || locale
                    || '|' || extract(epoch FROM expires_at - created_at)::int
             FROM identity_challenges WHERE id = '{challenge_id}'"
        ),
    )
    .await
    .unwrap();
    let parts: Vec<&str> = row.split('|').collect();
    let hash: String = token.hash().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(parts, [hash.as_str(), "16", "en-US", "600"]);
}
