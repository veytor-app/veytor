//! ADR 0014 A2 and A11: confirmation by code racing a pipeline move, a job closure, the purge,
//! and a replacement code, each in both orders.

use ats_core::fast_apply::codes::{confirmation_token_hash, resend};
use ats_core::fast_apply::confirmation::phone::ByCode;
use ats_core::fast_apply::purge;
use ats_core::identity::cleanup::purge_expired;
use ats_core::identity::verify::prove;

use super::*;

impl Fixture {
    async fn proven(&self, token: &LinkToken, code: &str) -> Uuid {
        prove(&self.pool, &self.keys, token, code, false, &self.clock)
            .await
            .unwrap()
            .expect("the code is right")
    }

    async fn code_confirm(&self, challenge: Uuid) -> Result<ByCode, ConfirmError> {
        self.confirming().by_code(challenge).await
    }

    async fn pending_phone(&self) -> (ApplicationSubmissionId, Uuid) {
        let (id, token, code) = self.phone_submit("New Person", 'b', Vec::new()).await;
        (id, self.proven(&token, &code).await)
    }
}

/// Holds the confirmation after it locked its submission and challenge.
const BEFORE_DOCUMENT: &str = "LOCK TABLE candidate_documents IN SHARE MODE";

#[tokio::test]
async fn a_resubmission_by_code_and_a_pipeline_move_keep_the_moved_stage_in_both_orders() {
    for confirmation_first in [true, false] {
        let fixture = fixture().await;
        let (_, token, code) = fixture.phone_submit("New Person", 'a', Vec::new()).await;
        fixture.confirmed_by_code(&token, &code).await;
        fixture.clock.advance(Duration::from_secs(3600));
        let (_, challenge) = fixture.pending_phone().await;
        let application: Uuid = fixture
            .scalar(&format!(
                "SELECT id FROM applications WHERE id <> '{}'",
                fixture.existing_application
            ))
            .await;
        let from: Uuid = fixture
            .scalar(&format!(
                "SELECT current_stage_id FROM applications WHERE id = '{application}'"
            ))
            .await;
        let (held, pid) = hold(
            &fixture,
            &format!("SELECT 1 FROM applications WHERE id = '{application}' FOR UPDATE"),
        )
        .await;
        let confirm = async {
            if !confirmation_first {
                until_waiters_on(&fixture.pool, pid, 1).await;
            }
            fixture.confirming().by_code(challenge).await
        };
        let movement = async {
            if confirmation_first {
                until_waiters_on(&fixture.pool, pid, 1).await;
            }
            move_application(&fixture, application, from).await;
        };

        let (result, (), ()) = tokio::join!(confirm, movement, async {
            until_waiters_on(&fixture.pool, pid, 2).await;
            held.commit().await.unwrap();
        });

        assert!(
            matches!(result, Ok(ByCode::Confirmed(_))),
            "{confirmation_first}: {result:?}"
        );
        let stage: Uuid = fixture
            .scalar(&format!(
                "SELECT current_stage_id FROM applications WHERE id = '{application}'"
            ))
            .await;
        assert_eq!(stage, fixture.interview_stage);
        assert_eq!(fixture.count("candidate_documents").await, 2);
    }
}

#[tokio::test]
async fn a_closure_that_wins_over_a_code_leaves_no_attachment() {
    let fixture = fixture().await;
    let (_, challenge) = fixture.pending_phone().await;
    let (held, pid) = hold(&fixture, CLOSE_JOB).await;

    let (result, ()) = tokio::join!(fixture.code_confirm(challenge), async {
        until_waiters_on(&fixture.pool, pid, 1).await;
        held.commit().await.unwrap();
    });

    assert!(
        matches!(result, Err(ConfirmError::JobState(_))),
        "{result:?}"
    );
    assert_eq!(fixture.count("candidate_documents").await, 0);
    assert_eq!(fixture.count("application_submissions").await, 0);
}

#[tokio::test]
async fn a_code_that_wins_commits_before_the_closure() {
    let fixture = fixture().await;
    let (_, challenge) = fixture.pending_phone().await;
    let (held, pid) = hold(&fixture, BEFORE_DOCUMENT).await;

    let (result, (), ()) = tokio::join!(
        fixture.code_confirm(challenge),
        async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            fixture.run(CLOSE_JOB).await;
        },
        async {
            until_waiters_on(&fixture.pool, pid, 2).await;
            held.commit().await.unwrap();
        }
    );

    assert!(matches!(result, Ok(ByCode::Confirmed(_))), "{result:?}");
    assert_eq!(fixture.count("candidate_documents").await, 1);
}

fn after_expiry() -> Timestamp {
    now()
        .checked_add(jiff::SignedDuration::from_hours(49))
        .unwrap()
}

#[tokio::test]
async fn a_code_that_holds_its_submission_keeps_it_from_the_purge() {
    let fixture = fixture().await;
    let (_, challenge) = fixture.pending_phone().await;
    let (held, pid) = hold(&fixture, BEFORE_DOCUMENT).await;

    let (result, ()) = tokio::join!(fixture.code_confirm(challenge), async {
        until_waiters_on(&fixture.pool, pid, 1).await;
        let purged = purge::expired(&fixture.pool, after_expiry()).await;
        assert_eq!(purged.unwrap(), 0);
        held.commit().await.unwrap();
    });

    assert!(matches!(result, Ok(ByCode::Confirmed(_))), "{result:?}");
    assert_eq!(fixture.count("application_submissions").await, 1);
    assert_eq!(fixture.count("candidate_documents").await, 1);
}

#[tokio::test]
async fn a_purge_that_wins_over_a_code_leaves_no_attachment() {
    let fixture = fixture().await;
    let (_, challenge) = fixture.pending_phone().await;
    let candidates = fixture.count("candidates").await;
    // The purge stops at the upload's deletion intent, holding the submission.
    let (held, pid) = hold(&fixture, "LOCK TABLE object_deletions IN SHARE MODE").await;

    let (purged, result, ()) = tokio::join!(
        purge::expired(&fixture.pool, after_expiry()),
        async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            fixture.confirming().by_code(challenge).await
        },
        async {
            until_waiters_on(&fixture.pool, pid, 2).await;
            held.commit().await.unwrap();
        }
    );

    assert_eq!(purged.unwrap(), 1);
    assert!(matches!(result, Ok(ByCode::Invalid)), "{result:?}");
    assert_eq!(fixture.count("candidates").await, candidates);
    assert_eq!(fixture.count("candidate_documents").await, 0);
    assert_eq!(fixture.count("privacy_consents").await, 0);
}

/// Gives `submission` a "Send a new code" token.
async fn resend_token(fixture: &Fixture, submission: ApplicationSubmissionId) -> LinkToken {
    let token = LinkToken::generate();
    fixture
        .run(&format!(
            "UPDATE application_submissions SET confirmation_token_sha256 = '{}'
             WHERE id = '{}'",
            confirmation_token_hash(token.expose()),
            submission.as_uuid()
        ))
        .await;
    token
}

#[tokio::test]
async fn a_replacement_code_that_wins_retires_the_proven_one() {
    let fixture = fixture().await;
    let (submission, challenge) = fixture.pending_phone().await;
    let token = resend_token(&fixture, submission).await;
    fixture.clock.advance(Duration::from_secs(120));

    let replaced = resend(
        &fixture.pool,
        fixture.org,
        token.expose(),
        fixture.clock_now(),
    )
    .await
    .unwrap();
    assert!(replaced.challenge_id().is_some());

    let result = fixture.confirming().by_code(challenge).await;
    assert!(matches!(result, Ok(ByCode::Invalid)), "{result:?}");
    assert_eq!(fixture.count("candidate_documents").await, 0);
}

#[tokio::test]
async fn a_code_that_wins_leaves_nothing_to_replace() {
    let fixture = fixture().await;
    let (submission, challenge) = fixture.pending_phone().await;
    let token = resend_token(&fixture, submission).await;
    fixture.clock.advance(Duration::from_secs(120));
    let at = fixture.clock_now();
    let (held, pid) = hold(&fixture, BEFORE_DOCUMENT).await;

    let (result, replaced, ()) = tokio::join!(
        fixture.code_confirm(challenge),
        async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            resend(&fixture.pool, fixture.org, token.expose(), at).await
        },
        async {
            until_waiters_on(&fixture.pool, pid, 2).await;
            held.commit().await.unwrap();
        }
    );

    assert!(matches!(result, Ok(ByCode::Confirmed(_))), "{result:?}");
    assert!(replaced.unwrap().challenge_id().is_none());
    assert_eq!(fixture.count("candidate_documents").await, 1);
}

/// The number's budget row, which a guess and a replacement code both take.
const HOLD_BUDGET: &str = "SELECT 1 FROM identity_phone_budget WHERE lane = 'public' FOR UPDATE";

#[tokio::test]
async fn a_guess_and_a_replacement_code_never_deadlock_in_either_order() {
    for guess_first in [true, false] {
        let fixture = fixture().await;
        let (submission, token, code) = fixture.phone_submit("New Person", 'b', Vec::new()).await;
        let resend_token = resend_token(&fixture, submission).await;
        fixture.clock.advance(Duration::from_secs(1800));
        // The code is still alive.
        fixture
            .run("UPDATE identity_challenges SET expires_at = expires_at + interval '1 hour'")
            .await;
        let at = fixture.clock_now();
        let (held, pid) = hold(&fixture, HOLD_BUDGET).await;
        let guess = async {
            if !guess_first {
                until_waiters_on(&fixture.pool, pid, 1).await;
            }
            prove(
                &fixture.pool,
                &fixture.keys,
                &token,
                &code,
                false,
                &fixture.clock,
            )
            .await
        };
        let replacement = async {
            if guess_first {
                until_waiters_on(&fixture.pool, pid, 1).await;
            }
            resend(&fixture.pool, fixture.org, resend_token.expose(), at).await
        };

        let (guessed, replaced, ()) = tokio::join!(guess, replacement, async {
            until_waiters_on(&fixture.pool, pid, 2).await;
            held.commit().await.unwrap();
        });

        let guessed = guessed.unwrap_or_else(|error| panic!("{guess_first}: {error:?}"));
        let replaced = replaced.unwrap_or_else(|error| panic!("{guess_first}: {error:?}"));
        assert_eq!(guessed.is_some(), guess_first, "{guess_first}");
        assert!(replaced.challenge_id().is_some(), "{guess_first}");
    }
}

/// The erasure of a confirmed phone submission and the cleanup of its expired challenge lock the
/// same rows. Each order stops one of them halfway and lets the other reach those rows.
#[tokio::test]
async fn an_erasure_and_the_cleanup_of_its_challenge_never_deadlock_in_either_order() {
    for erasure_first in [true, false] {
        let fixture = fixture().await;
        let (_, token, code) = fixture.phone_submit("New Person", 'a', Vec::new()).await;
        fixture.confirmed_by_code(&token, &code).await;
        assert_eq!(fixture.count("identity_evidence_links").await, 1);
        let candidate = CandidateId::from_uuid(
            fixture
                .scalar("SELECT candidate_id FROM identity_evidence_links")
                .await,
        );
        let stop = if erasure_first {
            // The erasure reaches the notices after the holders and the evidence, and before
            // the challenge of the submission.
            fixture
                .run(&format!(
                    "INSERT INTO privacy_notices
                         (id, organization_id, business_unit_id, candidate_id, phone_digest,
                          created_at, due_at, outcome, delivery)
                     SELECT gen_random_uuid(), organization_id, business_unit_id, candidate_id,
                            decode(repeat('01', 32), 'hex'), now(), now() + interval '1 day', 'pending', 'pending'
                     FROM identity_evidence_links WHERE candidate_id = '{}'",
                    candidate.as_uuid()
                ))
                .await;
            "SELECT 1 FROM privacy_notices FOR UPDATE"
        } else {
            // The cleanup cascades into the deliveries while it deletes the challenge.
            "LOCK TABLE identity_deliveries IN SHARE MODE"
        };
        let (held, pid) = hold(&fixture, stop).await;
        // Past every expiry.
        let at: Timestamp = "2040-01-01T00:00:00Z".parse().unwrap();
        let (done, finished) = tokio::sync::oneshot::channel();
        let erasure = async {
            if !erasure_first {
                until_waiters_on(&fixture.pool, pid, 1).await;
            }
            fixture.erase(candidate).await;
        };
        let cleanup = async {
            if erasure_first {
                until_waiters_on(&fixture.pool, pid, 1).await;
            }
            let report = purge_expired(&fixture.pool, at).await;
            let _ = done.send(());
            report
        };

        let ((), cleanup, ()) = tokio::join!(erasure, cleanup, async {
            tokio::select! {
                _ = finished, if erasure_first => {}
                () = until_waiters_on(&fixture.pool, pid, 2) => {}
            }
            held.commit().await.unwrap();
        });

        cleanup.unwrap();
        assert_eq!(fixture.count("identity_evidence_links").await, 0);
        assert_eq!(fixture.count("identity_challenges").await, 0);
    }
}
