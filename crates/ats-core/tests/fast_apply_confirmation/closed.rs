//! A code or a confirmation email queued for a job that takes no applications by the time it is
//! sent, because it closed or its unit was archived, is not sent (§7.6).

use ats_core::fast_apply::codes::SubmissionContacts;
use ats_core::identity::RecordingCodeChannel;
use ats_core::identity::send::{Delivered, Sender, deliver};

use super::mail::{confirmation_mail, counting};
use super::*;

#[derive(Debug, Clone, Copy)]
enum Cause {
    JobClosed,
    UnitArchived,
}

async fn stop_applications(fixture: &Fixture, cause: Cause) {
    match cause {
        Cause::JobClosed => {
            let job = fixture.job.as_uuid();
            fixture
                .run(&format!(
                    "UPDATE jobs SET status = 'closed', closed_at = now() WHERE id = '{job}'"
                ))
                .await;
        }
        Cause::UnitArchived => {
            testing::set_business_unit_state(&fixture.pool, fixture.unit, true, false).await;
        }
    }
}

async fn a_stored_code_is_not_delivered(cause: Cause) {
    let fixture = fixture().await;
    let phone = Key::Phone("+14155550100", LinkToken::generate());
    let (_, outcome) = fixture
        .store_submission(phone, "New Person", 'a', &[], Vec::new())
        .await;
    let intake::Outcome::Stored {
        code: Some(challenge),
    } = outcome
    else {
        panic!("no code was requested");
    };
    stop_applications(&fixture, cause).await;
    let channel = RecordingCodeChannel::new();
    let submissions = SubmissionContacts::new(fixture.pool.clone());
    let sender = Sender {
        keys: &fixture.keys,
        channel: &channel,
        clock: &fixture.clock,
        origin: ORIGIN,
        submissions: &submissions,
    };

    let delivered = deliver(&fixture.pool, &sender, challenge).await.unwrap();

    assert_ne!(delivered, Delivered::Sent);
    assert!(channel.sent().is_empty());
    for table in ["identity_send_quota", "identity_deliveries"] {
        assert_eq!(fixture.count(table).await, 0, "{table}");
    }
}

#[tokio::test]
async fn a_code_stored_before_its_job_closed_is_not_delivered() {
    a_stored_code_is_not_delivered(Cause::JobClosed).await;
}

#[tokio::test]
async fn a_code_stored_before_its_unit_was_archived_is_not_delivered() {
    a_stored_code_is_not_delivered(Cause::UnitArchived).await;
}

async fn a_queued_email_is_retired_and_the_next_one_is_sent(cause: Cause) {
    let fixture = fixture().await;
    fixture.submit("New Person", 'a').await;
    let neighbor = fixture.neighbor().await;
    neighbor.submit("Other Person", 'b').await;
    stop_applications(&fixture, cause).await;
    let sender = counting();
    let mail = confirmation_mail(&fixture, sender.clone());

    assert_eq!(mail.drain().await.unwrap(), 2);

    assert_eq!(sender.sends.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(fixture.count("confirmation_email_outbox").await, 0);
    assert_eq!(fixture.count("application_submissions").await, 2);
}

#[tokio::test]
async fn an_email_queued_before_its_job_closed_is_not_sent() {
    a_queued_email_is_retired_and_the_next_one_is_sent(Cause::JobClosed).await;
}

#[tokio::test]
async fn an_email_queued_before_its_unit_was_archived_is_not_sent() {
    a_queued_email_is_retired_and_the_next_one_is_sent(Cause::UnitArchived).await;
}
