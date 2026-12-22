//! Password and OIDC sign-in share the per-IP failure counter.
#![cfg(feature = "test-support")]

use ats_core::auth::throttle::{AttemptKeys, IP_LIMIT, LoginThrottle, ThrottleLimit, WINDOW};
use ats_core::db;
use ats_core::testing::TestDatabase;

#[tokio::test]
async fn sso_starts_reserve_the_shared_ip_counter_until_the_outcome_is_known() {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let throttle = LoginThrottle::new(pool.clone());
    let now = "2026-11-30T10:00:00Z".parse().unwrap();
    let ip = "192.0.2.20".parse().unwrap();

    // A failed password attempt counts toward the same limit.
    let _failure = throttle
        .reserve(AttemptKeys::new("sso-org", "member@example.com", ip), now)
        .await
        .unwrap()
        .unwrap();
    for _ in 1..IP_LIMIT {
        let success = throttle.reserve_ip(ip, now).await.unwrap().unwrap();
        throttle.release_ip(success).await.unwrap();
    }
    for _ in 1..IP_LIMIT {
        let _failure = throttle.reserve_ip(ip, now).await.unwrap().unwrap();
    }
    let exceeded = throttle.reserve_ip(ip, now).await.unwrap().unwrap_err();
    assert_eq!(exceeded.limit, ThrottleLimit::Ip);
    assert_eq!(exceeded.retry_after, WINDOW);
    let password_exceeded = throttle
        .reserve(AttemptKeys::new("sso-org", "other@example.com", ip), now)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(password_exceeded.limit, ThrottleLimit::Ip);
    pool.close().await;
}
