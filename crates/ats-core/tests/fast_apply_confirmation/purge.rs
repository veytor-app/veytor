//! The purge of expired submissions (§5.7), on the injectable clock.

use ats_core::fast_apply::purge;

use super::*;

const HOUR: Duration = Duration::from_secs(3600);

impl Fixture {
    async fn purge(&self) -> u64 {
        purge::expired(&self.pool, self.clock_now()).await.unwrap()
    }
}

#[tokio::test]
async fn an_expired_submission_goes_with_its_credentials_and_upload_and_is_counted() {
    let fixture = fixture().await;
    let submission = fixture.submit("New Person", 'a').await;
    fixture.session(submission).await;
    fixture.clock.advance(HOUR * 47);
    assert_eq!(fixture.purge().await, 0);
    assert_eq!(fixture.count("application_submissions").await, 1);
    fixture.clock.advance(HOUR * 25);

    assert_eq!(fixture.purge().await, 1);

    for table in [
        "application_submissions",
        "application_confirmation_sessions",
        "portal_links",
        "confirmation_email_outbox",
        "confirmation_email_windows",
        "confirmation_email_days",
    ] {
        assert_eq!(fixture.count(table).await, 0, "{table}");
    }
    assert_eq!(fixture.count("object_deletions").await, 1);
    let expired: i64 = fixture
        .scalar("SELECT dropped_count FROM job_intake_drops WHERE reason = 'expired'")
        .await;
    assert_eq!(expired, 1);
    let reason: String = fixture
        .scalar(
            "SELECT details ->> 'reason' FROM audit_logs
             WHERE action = 'application.submission_dropped'",
        )
        .await;
    assert_eq!(reason, "expired");
    assert_eq!(fixture.purge().await, 0);
}

#[tokio::test]
async fn a_confirmed_submission_and_one_that_is_held_stay() {
    let fixture = fixture().await;
    let confirmed = fixture.submit("New Person", 'a').await;
    let proof = fixture.session(confirmed).await;
    fixture.confirm(&proof, confirmed).await.unwrap();
    let held = fixture.submit("New Person", 'b').await;
    fixture.clock.advance(HOUR * 49);
    let (lock, _) = hold(&fixture, &lock_submission(held)).await;

    assert_eq!(fixture.purge().await, 0);
    lock.commit().await.unwrap();
    assert_eq!(fixture.purge().await, 1);

    assert_eq!(fixture.count("application_submissions").await, 1);
    assert_eq!(fixture.count("candidate_documents").await, 1);
}
