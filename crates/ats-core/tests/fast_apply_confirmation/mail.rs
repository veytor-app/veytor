//! ADR 0014 A1: stalled confirmation mail holds neither the deletion of objects nor its
//! connections.

use std::future::pending;
use std::sync::atomic::{AtomicUsize, Ordering};

use ats_core::db::DbError;
use ats_core::fast_apply::delivery::MAIL_ATTEMPTS;
use ats_core::privacy::jobs::{
    EnqueueDueDeletions, delete_due_objects_job, enqueue_due_deletions_job,
};
use ats_core::repo::object_deletions::{self, DeletionReason, Due, DueClock, NewDeletion};
use ats_core::safe_cause::SafeCause;
use ats_core::storage::{
    ContentKind, DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore, ObjectKey, ObjectStore,
};
use tokio::sync::Semaphore;

use super::*;

/// Accepts no email: every send stays open.
struct Stalled {
    entered: Semaphore,
}

impl EmailSender for Stalled {
    fn send(&self, _: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            self.entered.add_permits(1);
            pending().await
        })
    }
}

#[tokio::test]
async fn another_organization_drains_its_deletions_while_every_mail_attempt_is_stalled() {
    let fixture = fixture().await;
    for file in ['a', 'b', 'c'] {
        fixture.submit("New Person", file).await;
    }
    let sender = Arc::new(Stalled {
        entered: Semaphore::new(0),
    });
    let mail = ConfirmationMail::new(
        fixture.pool.clone(),
        fixture.keys.clone(),
        sender.clone(),
        ORIGIN.to_owned(),
        Arc::new(ManualClock::new(now()).holding_every_sleep()),
        Duration::from_secs(5),
        Duration::from_secs(600),
    );
    let stalled: Vec<_> = (0..MAIL_ATTEMPTS)
        .map(|_| {
            let mail = mail.clone();
            tokio::spawn(async move { mail.drain().await })
        })
        .collect();
    let attempts = u32::try_from(MAIL_ATTEMPTS).unwrap();
    sender
        .entered
        .acquire_many(attempts)
        .await
        .unwrap()
        .forget();
    assert_eq!(mail.drain().await.unwrap(), 0, "the replica is saturated");

    let (other, _) = testing::create_organization(&fixture.pool, "elsewhere").await;
    let files = tempfile::tempdir().unwrap();
    let store: Arc<dyn ObjectStore> = Arc::new(LocalFsObjectStore::new(
        files.path().to_path_buf(),
        b"0123456789abcdef0123456789abcdef".to_vec().into(),
        DEFAULT_MAX_OBJECT_BYTES,
        Arc::new(ManualClock::new(now())),
    ));
    let key = ObjectKey::for_organization(other.as_uuid(), "resumes", "stalled-mail").unwrap();
    store
        .put(&key, &testing::erasure::pdf_with("cv"), ContentKind::Pdf)
        .await
        .unwrap();
    let mut tx = testing::tenant_tx(&fixture.pool, other).await;
    object_deletions::schedule(
        &mut tx,
        &NewDeletion {
            object_key: &key,
            reason: DeletionReason::Disposed,
            erasure_request_id: None,
            due: Due::At(now()),
        },
        now(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let due = DueClock::Injected(Arc::new(ManualClock::new(now())));
    let deletions = delete_due_objects_job(fixture.pool.clone(), Some(store.clone()), due.clone())
        .await
        .unwrap();
    let enqueue = enqueue_due_deletions_job(fixture.pool.clone(), deletions.clone(), due)
        .await
        .unwrap();
    enqueue.enqueue(&EnqueueDueDeletions {}).await.unwrap();
    assert!(
        enqueue
            .worker()
            .process_next_task()
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        deletions
            .worker()
            .process_next_task()
            .await
            .unwrap()
            .is_some()
    );

    let left: i64 = fixture
        .scalar(&format!(
            "SELECT count(*) FROM object_deletions WHERE organization_id = '{}'",
            other.as_uuid()
        ))
        .await;
    assert_eq!(left, 0);
    assert!(store.get(&key).await.is_err());
    assert!(stalled.iter().all(|attempt| !attempt.is_finished()));
    for attempt in stalled {
        attempt.abort();
    }
}

/// Accepts every email and counts them.
pub(super) struct Counting {
    pub(super) sends: AtomicUsize,
}

impl EmailSender for Counting {
    fn send(&self, _: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            self.sends.fetch_add(1, Ordering::SeqCst);
            Ok(SentEmail {
                message_id: "counted".to_owned(),
            })
        })
    }
}

pub(super) fn counting() -> Arc<Counting> {
    Arc::new(Counting {
        sends: AtomicUsize::new(0),
    })
}

pub(super) fn confirmation_mail(fixture: &Fixture, sender: Arc<Counting>) -> ConfirmationMail {
    confirmation_mail_waiting(fixture, sender, Duration::from_millis(500))
}

fn confirmation_mail_waiting(
    fixture: &Fixture,
    sender: Arc<Counting>,
    lock_timeout: Duration,
) -> ConfirmationMail {
    ConfirmationMail::new(
        fixture.pool.clone(),
        fixture.keys.clone(),
        sender,
        ORIGIN.to_owned(),
        Arc::new(ManualClock::new(now()).holding_every_sleep()),
        lock_timeout,
        Duration::from_secs(10),
    )
}

/// A queued email whose first attempt timed out on the submission's lock.
async fn timed_out() -> (
    Fixture,
    ApplicationSubmissionId,
    Arc<Counting>,
    ConfirmationMail,
) {
    let fixture = fixture().await;
    let submission = fixture.submit("New Person", 'a').await;
    let sender = counting();
    let mail = confirmation_mail(&fixture, sender.clone());
    let (holder, _) = hold(&fixture, &lock_submission(submission)).await;
    assert!(matches!(mail.drain().await, Err(DbError::LockTimeout)));
    assert_eq!(sender.sends.load(Ordering::SeqCst), 0);
    holder.rollback().await.unwrap();
    (fixture, submission, sender, mail)
}

#[tokio::test]
async fn an_email_whose_lock_timed_out_is_sent_once_by_the_next_drain() {
    let (_fixture, _, sender, mail) = timed_out().await;

    assert_eq!(mail.drain().await.unwrap(), 1);
    assert_eq!(mail.drain().await.unwrap(), 0);

    assert_eq!(sender.sends.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn nothing_is_sent_for_a_submission_removed_after_a_timed_out_attempt() {
    let (fixture, submission, sender, mail) = timed_out().await;
    // As every removal does, with the payload and the link removed first.
    for (table, column) in [
        ("confirmation_email_outbox", "application_submission_id"),
        ("portal_links", "application_submission_id"),
        ("application_submissions", "id"),
    ] {
        fixture
            .run(&format!(
                "DELETE FROM {table} WHERE {column} = '{}'",
                submission.as_uuid()
            ))
            .await;
    }

    mail.drain().await.unwrap();

    assert_eq!(sender.sends.load(Ordering::SeqCst), 0);
}

/// Fails every statement of `event` on the outbox that `condition` selects, with `code`.
async fn refuse_outbox(fixture: &Fixture, event: &str, condition: &str, code: &str) {
    fixture
        .run(&format!(
            "CREATE FUNCTION refuse_outbox() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION USING ERRCODE = '{code}'; END $$"
        ))
        .await;
    fixture
        .run(&format!(
            "CREATE TRIGGER refuse_outbox BEFORE {event} ON confirmation_email_outbox
             FOR EACH ROW WHEN ({condition}) EXECUTE FUNCTION refuse_outbox()"
        ))
        .await;
}

async fn allow_outbox(fixture: &Fixture) {
    fixture
        .run("DROP TRIGGER refuse_outbox ON confirmation_email_outbox")
        .await;
    fixture.run("DROP FUNCTION refuse_outbox()").await;
}

#[tokio::test]
async fn an_email_whose_session_the_database_ended_is_sent_once_by_a_later_drain() {
    let fixture = fixture().await;
    let submission = fixture.submit("New Person", 'a').await;
    let sender = counting();
    let mail = confirmation_mail_waiting(&fixture, sender.clone(), Duration::from_secs(60));
    let (holder, pid) = hold(&fixture, &lock_submission(submission)).await;
    let attempt = tokio::spawn({
        let mail = mail.clone();
        async move { mail.drain().await }
    });
    until_waiters_on(&fixture.pool, pid, 1).await;
    fixture
        .run(&format!(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
             WHERE {pid} = ANY(pg_blocking_pids(pid))"
        ))
        .await;
    let ended = attempt.await.unwrap().unwrap_err();
    assert_eq!(SafeCause::of(&ended).sqlstate.as_deref(), Some("57P01"));
    holder.rollback().await.unwrap();

    assert_eq!(mail.drain().await.unwrap(), 1);
    assert_eq!(mail.drain().await.unwrap(), 0);

    assert_eq!(sender.sends.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_release_that_failed_is_tried_again_by_the_next_drain_of_a_clone() {
    let fixture = fixture().await;
    let submission = fixture.submit("New Person", 'a').await;
    let sender = counting();
    let mail = confirmation_mail(&fixture, sender.clone());
    refuse_outbox(&fixture, "UPDATE", "NEW.claimed_at IS NULL", "08006").await;
    let (holder, _) = hold(&fixture, &lock_submission(submission)).await;
    assert!(matches!(mail.drain().await, Err(DbError::LockTimeout)));
    holder.rollback().await.unwrap();
    // The release fails again: the claim stays, and it is kept for later.
    assert_eq!(mail.drain().await.unwrap(), 0);
    allow_outbox(&fixture).await;

    assert_eq!(mail.clone().drain().await.unwrap(), 1);
    assert_eq!(mail.drain().await.unwrap(), 0);

    assert_eq!(sender.sends.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_error_of_one_row_keeps_its_claim_and_the_next_row_is_sent() {
    let fixture = fixture().await;
    let broken = fixture.submit("New Person", 'a').await;
    fixture.submit("Other Person", 'b').await;
    fixture
        .run(&format!(
            "UPDATE application_submissions SET pending_consents = '[1]' WHERE id = '{}'",
            broken.as_uuid()
        ))
        .await;
    fixture
        .run(&format!(
            "UPDATE confirmation_email_outbox SET created_at = created_at - interval '1 hour'
             WHERE application_submission_id = '{}'",
            broken.as_uuid()
        ))
        .await;
    let sender = counting();
    let mail = confirmation_mail(&fixture, sender.clone());

    assert!(matches!(mail.drain().await, Err(DbError::Query(_))));
    assert_eq!(mail.drain().await.unwrap(), 1);
    assert_eq!(mail.drain().await.unwrap(), 0);

    assert_eq!(sender.sends.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.count("confirmation_email_outbox").await, 1);
}

#[tokio::test]
async fn only_an_error_of_no_single_row_stops_a_run() {
    let fixture = fixture().await;
    for (code, expected) in [
        ("08006", true),
        ("57P01", true),
        ("53100", true),
        ("53300", true),
        ("P0001", false),
        ("23505", false),
    ] {
        let raise = format!("DO $$ BEGIN RAISE EXCEPTION USING ERRCODE = '{code}'; END $$");
        let error = DbError::from(
            sqlx::query(&raise)
                .execute(&fixture.pool)
                .await
                .unwrap_err(),
        );
        assert_eq!(error.is_no_single_rows_fault(), expected, "{code}");
    }
}

#[tokio::test]
async fn a_failure_after_the_provider_call_sends_no_second_email() {
    for code in ["55P03", "08006", "57P01", "53100"] {
        let fixture = fixture().await;
        fixture.submit("New Person", 'a').await;
        refuse_outbox(&fixture, "DELETE", "true", code).await;
        let sender = counting();
        let mail = confirmation_mail(&fixture, sender.clone());

        assert!(mail.drain().await.is_err(), "{code}");
        allow_outbox(&fixture).await;
        assert_eq!(mail.drain().await.unwrap(), 0, "{code}");

        assert_eq!(sender.sends.load(Ordering::SeqCst), 1, "{code}");
    }
}
