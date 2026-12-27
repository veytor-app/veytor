//! A business unit archived between the submission and the proof: the submission is dropped as
//! one of a job that closed before the confirmation (§7.6).

use super::*;

async fn archive(fixture: &Fixture) {
    testing::set_business_unit_state(&fixture.pool, fixture.unit, true, false).await;
}

/// Nothing of the submission reached a candidate, and it was dropped once.
async fn assert_dropped(fixture: &Fixture) {
    for table in [
        "application_submissions",
        "candidate_documents",
        "privacy_consents",
    ] {
        assert_eq!(fixture.count(table).await, 0, "{table}");
    }
    assert_eq!(fixture.count("object_deletions").await, 1);
    let reasons: String = fixture
        .scalar(
            "SELECT string_agg(details ->> 'reason', ',') FROM audit_logs
             WHERE action = 'application.submission_dropped'",
        )
        .await;
    assert_eq!(reasons, "job_closed");
}

#[tokio::test]
async fn a_unit_archived_before_the_email_link_is_followed_keeps_nothing() {
    let fixture = fixture().await;
    let pending = vec![ticked(&fixture, Purpose::TalentPool).await];
    let submission = fixture
        .submit_with(EMAIL, "New Person", 'a', &[], pending)
        .await;
    let proof = fixture.session(submission).await;
    let candidates = fixture.count("candidates").await;
    archive(&fixture).await;

    let refused = fixture.confirm(&proof, submission).await;

    assert!(
        matches!(refused, Err(ConfirmError::UnitArchived)),
        "{refused:?}"
    );
    assert_eq!(fixture.count("candidates").await, candidates);
    assert_eq!(fixture.count("applications").await, 1);
    assert_dropped(&fixture).await;
}

#[tokio::test]
async fn a_unit_archived_before_a_portal_session_confirms_keeps_nothing() {
    let (fixture, submission, proof) = pending(SessionKind::Portal).await;
    archive(&fixture).await;

    let refused = fixture.confirm(&proof, submission).await;

    assert!(
        matches!(refused, Err(ConfirmError::UnitArchived)),
        "{refused:?}"
    );
    assert_eq!(fixture.count("candidates").await, 1);
    assert_eq!(fixture.count("applications").await, 1);
    assert_dropped(&fixture).await;
}

#[tokio::test]
async fn a_unit_archived_before_the_code_is_entered_keeps_nothing() {
    let fixture = fixture().await;
    let pending = vec![ticked(&fixture, Purpose::TalentPool).await];
    let (_, token, code) = fixture.phone_submit("New Person", 'a', pending).await;
    let candidates = fixture.count("candidates").await;
    archive(&fixture).await;
    let challenge = ats_core::identity::verify::prove(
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

    let refused = fixture.confirming().by_code(challenge).await;

    assert!(
        matches!(refused, Err(ConfirmError::UnitArchived)),
        "{refused:?}"
    );
    assert_eq!(fixture.count("candidates").await, candidates);
    assert_eq!(fixture.count("applications").await, 1);
    assert_dropped(&fixture).await;
}

#[tokio::test]
async fn a_replay_after_the_unit_is_archived_answers_as_before() {
    let fixture = fixture().await;
    let submission = fixture.submit("New Person", 'a').await;
    let proof = fixture.session(submission).await;
    let confirmed = fixture.confirm(&proof, submission).await.unwrap();
    archive(&fixture).await;

    let replayed = fixture.confirm(&proof, submission).await.unwrap();

    assert_eq!(replayed, confirmed);
}
