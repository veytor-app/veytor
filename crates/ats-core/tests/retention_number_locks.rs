//! ATS-002 I1 criterion 10 (ADR 0010 section 9): retention erases up to 100 candidates per
//! transaction, so two batches can hold disjoint candidates (`SKIP LOCKED`) and still share phone
//! numbers across units. A batch takes its candidate locks first and then the number locks of all
//! its phones in ascending key order, so neither waits for the other in a cycle and neither rolls
//! back.

use ats_core::candidates::{CandidateDraft, ValidCandidate, ValidationContext, validate};
use ats_core::country_packs::CountryCode;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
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

/// Two batches that hold disjoint candidates and need the same two numbers, in opposite orders.
/// Run many times: without one lock order a cycle forms and the database rolls one back.
#[tokio::test]
async fn two_overlapping_batches_sharing_numbers_in_different_orders_both_commit() {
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
    let (p, q) = ("+14155550101", "+14155550102");

    let create = |unit: BusinessUnitId, name: &'static str, phone: &'static str| {
        let pool = pool.clone();
        async move {
            let mut tx = testing::tenant_tx(&pool, org).await;
            let id = repo::candidates::create(
                &mut tx,
                unit,
                CandidateId::new(),
                &with_phone(org, name, phone),
                CreatedBy::User(user),
                now(),
                now(),
            )
            .await
            .unwrap()
            .id;
            tx.commit().await.unwrap();
            id
        }
    };
    // Batch one holds the candidates of unit A, batch two those of unit B: disjoint rows that
    // share the two numbers across units.
    let batch_one = [
        (unit_a, create(unit_a, "A one", p).await, p),
        (unit_a, create(unit_a, "A two", q).await, q),
    ];
    let batch_two = [
        (unit_b, create(unit_b, "B one", p).await, p),
        (unit_b, create(unit_b, "B two", q).await, q),
    ];

    for round in 0..25 {
        let both_locked = tokio::sync::Barrier::new(2);
        // Each batch takes its candidate locks, in its own order, and then the number locks of
        // its candidates' phones in the order of those candidates: one and two take them as
        // p, q and q, p.
        let run = |batch: [(BusinessUnitId, CandidateId, &'static str); 2], reversed: bool| {
            let pool = pool.clone();
            let keys = keys.clone();
            let both_locked = &both_locked;
            async move {
                let mut tx = testing::tenant_tx(&pool, org).await;
                let mut phones = Vec::new();
                for (unit, id, phone) in batch {
                    repo::candidates::get_for_update(&mut tx, unit, id)
                        .await
                        .unwrap()
                        .unwrap();
                    phones.push(phone);
                }
                if reversed {
                    phones.reverse();
                }
                // Both batches have locked their candidates before either asks for a number.
                both_locked.wait().await;
                repo::number_locks::lock(&mut tx, &keys, phones.iter().copied())
                    .await
                    .map_err(|err| format!("round {round}: {err:?}"))?;
                tx.commit().await.map_err(|err| format!("{err:?}"))?;
                Ok::<_, String>(())
            }
        };
        let (one, two) = tokio::join!(run(batch_one, false), run(batch_two, true));
        one.unwrap();
        two.unwrap();
    }
    pool.close().await;
}
