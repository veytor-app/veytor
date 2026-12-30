use ats_core::{
    db,
    ids::UserId,
    outreach::keys::LinkKeys,
    privacy::notice::{NoticeState, NoticeStatus},
    repo::{
        candidates::CreatedBy,
        outreach::{self, Facts, ProfileWrite, notice},
        privacy_notice,
    },
    testing::{self, TestDatabase},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use jiff::Timestamp;

fn keys(current: &str) -> LinkKeys {
    LinkKeys::from_lookup(&|name| match name {
        "OUTREACH_LINK_KEY_ID" => Some(current.to_owned()),
        "OUTREACH_LINK_KEY" => Some(STANDARD.encode([if current == "k1" { 1 } else { 2 }; 32])),
        "OUTREACH_LINK_KEYS_PREVIOUS" if current == "k2" => {
            Some(format!("k1:{}", STANDARD.encode([1; 32])))
        }
        _ => None,
    })
    .unwrap()
    .unwrap()
}

#[tokio::test]
async fn revocation_waits_for_the_uncommitted_claim_and_wins_in_both_result_orders() {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    for accepted_first in [false, true] {
        let (org, unit) = testing::create_organization(
            &pool,
            if accepted_first {
                "accepted"
            } else {
                "inflight"
            },
        )
        .await;
        let now = Timestamp::now();
        let user = UserId::new();
        let candidate =
            testing::insert_candidate(&pool, org, unit, user, "Ada", "ada@example.org", now).await;
        let mut tx = testing::tenant_tx(&pool, org).await;
        let due = ats_core::outreach::notice_deadline(now);
        privacy_notice::put(
            &mut tx,
            unit,
            candidate,
            &NoticeState {
                status: Some(NoticeStatus::Pending),
                due_at: Some(due),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        outreach::save_profile(
            &mut tx,
            unit,
            candidate,
            ProfileWrite {
                facts: &Facts::default(),
                basis: None,
                due_at: Some(due),
                by: CreatedBy::User(user),
                at: now,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let old = keys("k1");
        let rotated = keys("k2");
        let identity = testing::digest_keys();
        let hash = testing::screening_hash_key();
        let mut tx = testing::tenant_tx(&pool, org).await;
        let send = notice::claim(&mut tx, candidate, &old.current, &hash)
            .await
            .unwrap()
            .unwrap();
        if accepted_first {
            tx.commit().await.unwrap();
            let mut result = testing::tenant_tx(&pool, org).await;
            assert!(
                notice::accept(&mut result, &send, &hash, &identity, 1)
                    .await
                    .unwrap()
            );
            tx = result;
        }
        let pid = testing::backend_pid(&mut tx).await;
        let mut revoke = testing::tenant_tx(&pool, org).await;
        let revoker = testing::backend_pid(&mut revoke).await;
        let next = rotated.clone();
        let task = tokio::spawn(async move {
            notice::revoke(&mut revoke, &next, "k1").await.unwrap();
            revoke.commit().await.unwrap();
        });
        testing::until_someone_waits_on(&pool, pid).await;
        let waiting:bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_locks WHERE pid=$1 AND locktype='advisory' AND NOT granted)")
            .bind(revoker).fetch_one(&pool).await.unwrap();
        assert!(waiting);
        tx.commit().await.unwrap();
        task.await.unwrap();
        let mut tx = testing::tenant_tx(&pool, org).await;
        assert!(
            !notice::accept(&mut tx, &send, &hash, &identity, 1)
                .await
                .unwrap()
        );
        assert_eq!(
            notice::gate(&mut tx, candidate, &identity).await.unwrap(),
            notice::Gate::Pending
        );
        assert!(
            notice::claim(&mut tx, candidate, &old.current, &hash)
                .await
                .unwrap()
                .is_none()
        );
        let replacement = notice::claim(&mut tx, candidate, &rotated.current, &hash)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        let mut tx = testing::tenant_tx(&pool, org).await;
        assert!(
            notice::accept(&mut tx, &replacement, &hash, &identity, 2)
                .await
                .unwrap()
        );
        assert_eq!(
            notice::gate(&mut tx, candidate, &identity).await.unwrap(),
            notice::Gate::Given
        );
        tx.commit().await.unwrap();
    }
}
