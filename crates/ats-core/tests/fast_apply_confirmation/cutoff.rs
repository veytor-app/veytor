//! ADR 0014 A1: intake and the candidate's erasure meet on the email's cutoff, in both orders.

use ats_core::privacy::erasure::{Erasure, ErasureStatus, Requester};
use ats_core::privacy::registry::CandidateRef;

use super::*;

async fn confirmed(fixture: &Fixture) -> CandidateId {
    let submission = fixture.submit("New Person", 'a').await;
    let proof = fixture.session(submission).await;
    fixture.confirm(&proof, submission).await.unwrap();
    CandidateId::from_uuid(
        fixture
            .scalar("SELECT candidate_id FROM application_submissions")
            .await,
    )
}

async fn erase(fixture: &Fixture, candidate: CandidateId) {
    // Past any legal hold.
    let reference = CandidateRef {
        business_unit_id: fixture.unit,
        candidate_id: candidate,
        at: "2040-01-01T00:00:00Z".parse().unwrap(),
    };
    let mut tx = testing::tenant_tx(&fixture.pool, fixture.org).await;
    let receipt = Erasure::new(fixture.pool.clone(), fixture.keys.clone())
        .erase(&mut tx, &reference, Requester::Staff(fixture.actor), None)
        .await
        .unwrap();
    assert_eq!(receipt.status, ErasureStatus::Completed);
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn an_intake_that_waits_for_an_erasure_keeps_its_new_submission() {
    let fixture = fixture().await;
    let candidate = confirmed(&fixture).await;
    let (held, pid) = hold(&fixture, "SELECT 1 FROM application_submissions FOR UPDATE").await;

    let ((), later, ()) = tokio::join!(
        erase(&fixture, candidate),
        async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            fixture.submit("New Person", 'b').await
        },
        async {
            until_waiters_on(&fixture.pool, pid, 2).await;
            held.commit().await.unwrap();
        }
    );

    let left: Uuid = fixture
        .scalar("SELECT id FROM application_submissions")
        .await;
    assert_eq!(left, later.as_uuid());
}

#[tokio::test]
async fn an_erasure_that_waits_for_an_intake_deletes_what_it_stored() {
    let fixture = fixture().await;
    let candidate = confirmed(&fixture).await;
    let (held, pid) = hold(&fixture, "SELECT 1 FROM jobs FOR UPDATE").await;

    let (_, (), ()) = tokio::join!(
        fixture.submit("New Person", 'b'),
        async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            erase(&fixture, candidate).await;
        },
        async {
            until_waiters_on(&fixture.pool, pid, 2).await;
            held.commit().await.unwrap();
        }
    );

    assert_eq!(fixture.count("application_submissions").await, 0);
}

/// ADR 0014 A11: one ascending order over the unconfirmed and the own submissions together.
#[tokio::test]
async fn an_erasure_locks_unconfirmed_and_own_submissions_in_one_ascending_order() {
    let fixture = fixture().await;
    let mut ids = [
        fixture.submit("New Person", 'a').await,
        fixture.submit("New Person", 'b').await,
    ];
    ids.sort_by_key(|id| id.as_uuid());
    let [own, unconfirmed] = ids;
    let proof = fixture.session(own).await;
    fixture.confirm(&proof, own).await.unwrap();
    let candidate = CandidateId::from_uuid(
        fixture
            .scalar(
                "SELECT candidate_id FROM application_submissions WHERE confirmed_at IS NOT NULL",
            )
            .await,
    );
    let (mut held, pid) = hold(&fixture, &lock_submission(own)).await;

    tokio::join!(erase(&fixture, candidate), async {
        until_waiters_on(&fixture.pool, pid, 1).await;
        sqlx::query(&lock_submission(unconfirmed))
            .execute(&mut *held)
            .await
            .expect("the erasure holds no later submission while it waits");
        held.commit().await.unwrap();
    });

    assert_eq!(fixture.count("application_submissions").await, 0);
}
