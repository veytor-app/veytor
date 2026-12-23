//! The start of a screening session against PostgreSQL (async screening spec §7.5): one
//! transaction writes the session, the opening, and its delivery, or nothing.

mod screening_support;

use ats_core::messaging::ChannelKind;
use ats_core::messaging::routing::Unavailable;
use ats_core::messaging::start::StartError;
use ats_core::queue::MessageDeliveryInput;
use screening_support::{Fixture, RecordingQueue};

#[tokio::test]
async fn an_email_start_writes_the_session_the_opening_and_its_delivery() {
    let fixture = Fixture::new().await;
    let application = fixture.application("a@example.test").await;
    fixture.questions(application).await;
    let queue = RecordingQueue::default();

    let started = fixture
        .start(&queue, application, ChannelKind::Email, false)
        .await
        .unwrap();

    assert_eq!(
        *queue.enqueued.lock().unwrap(),
        [MessageDeliveryInput {
            organization_id: fixture.org.as_uuid(),
            message_id: started.opening,
        }]
    );
    assert_eq!(
        fixture
            .text("SELECT status || ' ' || turn || ' ' || ai_review FROM messaging_sessions")
            .await,
        "initiated 1 pending"
    );
    let body = fixture.text("SELECT body FROM messaging_messages").await;
    assert!(body.contains("{link}"), "the link is derived at send time");
    assert!(body.contains("1 short questions"));
    assert_eq!(
        fixture
            .count("SELECT jsonb_array_length(notice_snapshot)::bigint FROM messaging_sessions")
            .await,
        3
    );
    assert_eq!(
        fixture
            .count(
                "SELECT count(*) FROM messaging_messages
                 WHERE role = 'opening' AND delivery_status = 'pending' AND proof_issue_seq IS NULL"
            )
            .await,
        1
    );
    assert_eq!(fixture.rows_written().await, 3);

    let again = fixture
        .start(&queue, application, ChannelKind::Email, false)
        .await;
    assert!(matches!(again, Err(StartError::AlreadyActive(_))));
}

#[tokio::test]
async fn a_phone_start_needs_the_attestation_and_draws_the_proof_order() {
    let fixture = Fixture::new().await;
    fixture.sms_account().await;
    let application = fixture.application("a@example.test").await;
    fixture.questions(application).await;
    let queue = RecordingQueue::default();

    let refused = fixture
        .start(&queue, application, ChannelKind::Sms, false)
        .await;
    assert!(matches!(refused, Err(StartError::AttestationRequired)));
    assert_eq!(fixture.rows_written().await, 0);

    fixture
        .start(&queue, application, ChannelKind::Sms, true)
        .await
        .unwrap();
    assert_eq!(
        fixture
            .count("SELECT count(*) FROM messaging_messages WHERE proof_issue_seq IS NOT NULL")
            .await,
        1
    );
    for table in [
        "messaging_sessions WHERE contact_permission",
        "audit_logs WHERE action = 'screening.started' AND details -> 'contact_permission'",
    ] {
        let basis = fixture
            .count(&format!(
                "SELECT count(*) FROM {table} ->> 'basis' = 'staff_attestation'"
            ))
            .await;
        assert_eq!(basis, 1, "{table}");
    }

    // The number moves to another candidate while the first session is still open on it.
    fixture
        .run("UPDATE candidates SET phone = NULL, phone_digest = NULL")
        .await;
    let other = fixture.application("b@example.test").await;
    fixture.questions(other).await;
    let busy = fixture.start(&queue, other, ChannelKind::Sms, true).await;
    assert!(matches!(
        busy,
        Err(StartError::ChannelUnavailable(reasons))
            if reasons == [(ChannelKind::Sms, Unavailable::AddressBusy)]
    ));
}

#[tokio::test]
async fn a_start_that_cannot_enqueue_leaves_nothing() {
    let fixture = Fixture::new().await;
    let application = fixture.application("a@example.test").await;
    fixture.questions(application).await;
    let queue = RecordingQueue {
        fail: true,
        ..RecordingQueue::default()
    };

    let failed = fixture
        .start(&queue, application, ChannelKind::Email, false)
        .await;

    assert!(matches!(failed, Err(StartError::Db(_))));
    assert_eq!(fixture.rows_written().await, 0);
}

#[tokio::test]
async fn a_job_without_questions_is_not_configured() {
    let fixture = Fixture::new().await;
    let application = fixture.application("a@example.test").await;

    let refused = fixture
        .start(
            &RecordingQueue::default(),
            application,
            ChannelKind::Email,
            false,
        )
        .await;

    assert!(matches!(refused, Err(StartError::NotConfigured)));
    assert_eq!(fixture.rows_written().await, 0);
}
