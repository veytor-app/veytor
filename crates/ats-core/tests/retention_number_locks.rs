//! ATS-002 I1 criterion 14 (ADR 0010 section 9): two retention sweeps claim disjoint candidates
//! (`SKIP LOCKED`) that share phone numbers across units. Each transaction erases one candidate
//! (ADR 0014 A11), taking its candidate lock before its number lock, so neither sweep waits for
//! the other in a cycle and neither rolls back.

use ats_core::candidates::{CandidateDraft, ValidCandidate, ValidationContext, validate};
use ats_core::country_packs::CountryCode;
use ats_core::db;
use ats_core::ids::{CandidateId, OrganizationId};
use ats_core::privacy::{erasure::Erasure, sweep::sweep_organization};
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;

fn now() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

fn with_phone(org: OrganizationId, name: &str, phone: &str) -> ValidCandidate {
    validate(
        CandidateDraft {
            full_name: name.to_owned(),
            email: None,
            phone: Some(phone.to_owned()),
            phone_country_code: None,
            tax_id: None,
            linkedin_url: None,
            postal_code: None,
            country_code: None,
            locale: None,
        },
        &ValidationContext {
            organization: org,
            unit_country: CountryCode::parse("US").unwrap(),
            keys: &testing::digest_keys(),
        },
    )
    .unwrap()
}

#[test]
fn number_locks_are_taken_in_one_ascending_order_whatever_the_candidate_order() {
    let keys = testing::digest_keys();
    let org = OrganizationId::new();
    let numbers = [
        "+14155550101",
        "+14155550102",
        "+14155550103",
        "+14155550104",
    ];
    let ascending = repo::number_locks::lock_keys(&keys, org, numbers);
    assert_eq!(ascending.len(), 4);
    assert!(ascending.windows(2).all(|pair| pair[0] < pair[1]));
    let mut reversed = numbers;
    reversed.reverse();
    assert_eq!(
        repo::number_locks::lock_keys(&keys, org, reversed),
        ascending
    );
    // A number held by two candidates is one lock; another organization's number is another.
    assert_eq!(
        repo::number_locks::lock_keys(&keys, org, [numbers[0], numbers[0]]).len(),
        1
    );
    assert_ne!(
        repo::number_locks::lock_keys(&keys, OrganizationId::new(), [numbers[0]]),
        repo::number_locks::lock_keys(&keys, org, [numbers[0]])
    );
}

/// Two production sweeps claim disjoint candidates with the same numbers in opposing ID order.
#[tokio::test]
async fn two_overlapping_sweeps_sharing_numbers_in_different_orders_both_commit() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit_a) = testing::create_organization(&pool, "batches").await;
    let unit_b = testing::create_business_unit(&pool, org, "second").await;
    let user = testing::insert_user(
        &pool,
        org,
        "owner@example.com",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    let keys = testing::digest_keys();
    let mut phones = ["+14155550101", "+14155550102"];
    phones.sort_by_key(|number| repo::number_locks::lock_keys(&keys, org, [*number])[0]);
    let [low, high] = phones;
    let make_id = |id| CandidateId::from_uuid(uuid::Uuid::from_u128(id));
    let batch_a = [(unit_a, make_id(1), low), (unit_a, make_id(2), high)];
    let batch_b = [(unit_b, make_id(3), high), (unit_b, make_id(4), low)];
    let past_any_hold = now() - jiff::SignedDuration::from_hours(400 * 24);
    let mut seed = testing::tenant_tx(&pool, org).await;
    for (unit, id, phone) in batch_a.into_iter().chain(batch_b) {
        repo::candidates::create(
            &mut seed,
            &ats_core::testing::digest_keys(),
            unit,
            id,
            &with_phone(org, "Candidate", phone),
            CreatedBy::User(user),
            past_any_hold,
            now(),
        )
        .await
        .unwrap();
    }
    seed.commit().await.unwrap();

    let mut blocked_batch = testing::tenant_tx(&pool, org).await;
    for (unit, id, _) in batch_b {
        repo::candidates::get_for_update(&mut blocked_batch, unit, id)
            .await
            .unwrap()
            .unwrap();
    }
    let mut number = testing::tenant_tx(&pool, org).await;
    repo::number_locks::lock(&mut number, &keys, [low])
        .await
        .unwrap();
    let number_pid = testing::backend_pid(&mut number).await;
    let erasure = Erasure::new(pool.clone(), keys);
    let cutoff = now() + jiff::SignedDuration::from_hours(1);
    let run = || {
        let erasure = erasure.clone();
        tokio::spawn(async move { sweep_organization(&erasure, org, cutoff).await })
    };

    let mut first = run();
    testing::until_waiters_on_or_done(&pool, number_pid, 1, &mut first).await;
    blocked_batch.commit().await.unwrap();
    let mut second = run();
    testing::until_waiters_on_or_done(&pool, number_pid, 2, &mut second).await;
    number.commit().await.unwrap();

    let mut anonymized = 0;
    for handle in [first, second] {
        let report = handle.await.unwrap().unwrap();
        assert_eq!(report.skipped_candidates, 0);
        anonymized += report.retention_anonymized;
    }
    assert_eq!(anonymized, 4);
    let mut check = testing::tenant_tx(&pool, org).await;
    for (unit, id, _) in batch_a.into_iter().chain(batch_b) {
        let row = repo::candidates::get(&mut check, unit, id)
            .await
            .unwrap()
            .unwrap();
        assert!(row.is_anonymized(), "{id}");
    }
    check.commit().await.unwrap();
    pool.close().await;
}
