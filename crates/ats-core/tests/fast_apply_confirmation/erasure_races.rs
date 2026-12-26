//! ADR 0014 A2: the erasure of a candidate racing the phone finalization and the replacement code
//! of a challenge that names one of their confirmed submissions.

use std::pin::pin;

use ats_core::fast_apply::codes::resend;
use ats_core::fast_apply::confirmation::phone::ByCode;
use ats_core::identity::verify::prove;

use super::*;

/// The erasure stops here holding the candidate and the number lock, before any submission.
const BEFORE_SUBMISSIONS: &str = "LOCK TABLE identity_selections IN SHARE MODE";

/// The erasure stops here holding its submissions.
const AFTER_SUBMISSIONS: &str = "LOCK TABLE applications IN SHARE MODE";

struct Confirmed {
    candidate: CandidateId,
    /// The proven challenge of the confirmed submission.
    challenge: Uuid,
    /// Its "Send a new code" token.
    resend_token: LinkToken,
}

/// A candidate confirmed by the code of their phone, whose code is then proven a second time, as
/// by a double submit that has not reached finalization yet.
async fn confirmed_by_phone(fixture: &Fixture) -> Confirmed {
    let (submission, token, code) = fixture.phone_submit("New Person", 'b', Vec::new()).await;
    let resend_token = LinkToken::generate();
    fixture
        .run(&format!(
            "UPDATE application_submissions SET confirmation_token_sha256 = '{}'
             WHERE id = '{}'",
            ats_core::fast_apply::codes::confirmation_token_hash(resend_token.expose()),
            submission.as_uuid()
        ))
        .await;
    let challenge = prove(
        &fixture.pool,
        &fixture.keys,
        &token,
        &code,
        false,
        &fixture.clock,
    )
    .await
    .unwrap()
    .expect("the code is right");
    let outcome = fixture.confirming().by_code(challenge).await;
    assert!(matches!(outcome, Ok(ByCode::Confirmed(_))), "{outcome:?}");
    let candidate = CandidateId::from_uuid(
        fixture
            .scalar("SELECT candidate_id FROM application_submissions")
            .await,
    );
    fixture.clock.advance(Duration::from_secs(120));
    Confirmed {
        candidate,
        challenge,
        resend_token,
    }
}

async fn assert_nothing_left(fixture: &Fixture) {
    for table in [
        "application_submissions",
        "candidate_documents",
        "identity_challenges",
        "identity_deliveries",
        "identity_delivery_holders",
        "identity_evidence_links",
    ] {
        assert_eq!(fixture.count(table).await, 0, "{table}");
    }
}

// Each barrier below lets the finalization either finish or queue behind it, and releases at
// whichever happens: a finalization that queues must still finish without a deadlock.

#[tokio::test]
async fn a_phone_finalization_that_locks_first_does_not_deadlock_with_an_erasure() {
    let fixture = fixture().await;
    let confirmed = confirmed_by_phone(&fixture).await;
    let (held, pid) = hold(
        &fixture,
        &format!(
            "SELECT 1 FROM identity_challenges WHERE id = '{}' FOR UPDATE",
            confirmed.challenge
        ),
    )
    .await;
    let confirming = fixture.confirming();
    let mut finalization = pin!(confirming.by_code(confirmed.challenge));

    let early = tokio::select! {
        finalized = &mut finalization => Some(finalized),
        () = until_waiters_on(&fixture.pool, pid, 1) => None,
    };
    let finalized = match early {
        Some(finalized) => {
            held.commit().await.unwrap();
            fixture.erase(confirmed.candidate).await;
            finalized
        }
        None => {
            let (finalized, (), ()) =
                tokio::join!(finalization, fixture.erase(confirmed.candidate), async {
                    until_waiters_on(&fixture.pool, pid, 2).await;
                    held.commit().await.unwrap();
                });
            finalized
        }
    };

    assert!(matches!(finalized, Ok(ByCode::Invalid)), "{finalized:?}");
    assert_nothing_left(&fixture).await;
}

#[tokio::test]
async fn a_phone_finalization_during_an_erasure_does_not_deadlock() {
    let fixture = fixture().await;
    let confirmed = confirmed_by_phone(&fixture).await;
    let (held, pid) = hold(&fixture, BEFORE_SUBMISSIONS).await;

    let (finalized, ()) = tokio::join!(
        async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            let confirming = fixture.confirming();
            let mut finalization = pin!(confirming.by_code(confirmed.challenge));
            let early = tokio::select! {
                finalized = &mut finalization => Some(finalized),
                () = until_waiters_on(&fixture.pool, pid, 2) => None,
            };
            held.commit().await.unwrap();
            match early {
                Some(finalized) => finalized,
                None => finalization.await,
            }
        },
        fixture.erase(confirmed.candidate),
    );

    assert!(matches!(finalized, Ok(ByCode::Invalid)), "{finalized:?}");
    assert_nothing_left(&fixture).await;
}

#[tokio::test]
async fn a_replacement_code_asked_before_an_erasure_stores_nothing() {
    let fixture = fixture().await;
    let confirmed = confirmed_by_phone(&fixture).await;
    let challenges = fixture.count("identity_challenges").await;

    let replaced = resend(
        &fixture.pool,
        fixture.org,
        confirmed.resend_token.expose(),
        fixture.clock_now(),
    )
    .await
    .unwrap();

    assert!(replaced.challenge_id().is_none());
    assert_eq!(fixture.count("identity_challenges").await, challenges);
    fixture.erase(confirmed.candidate).await;
    assert_nothing_left(&fixture).await;
}

#[tokio::test]
async fn a_replacement_code_asked_during_an_erasure_does_not_wait_for_it() {
    let fixture = fixture().await;
    let confirmed = confirmed_by_phone(&fixture).await;
    let (held, pid) = hold(&fixture, AFTER_SUBMISSIONS).await;

    let (replaced, ()) = tokio::join!(
        async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            let replaced = resend(
                &fixture.pool,
                fixture.org,
                confirmed.resend_token.expose(),
                fixture.clock_now(),
            )
            .await;
            held.commit().await.unwrap();
            replaced
        },
        fixture.erase(confirmed.candidate),
    );

    assert!(replaced.unwrap().challenge_id().is_none());
    assert_nothing_left(&fixture).await;
}
