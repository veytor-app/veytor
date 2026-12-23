//! ADR 0014 A1: stalled confirmation mail holds neither the deletion of objects nor its
//! connections.

use std::future::pending;

use ats_core::fast_apply::delivery::MAIL_ATTEMPTS;
use ats_core::privacy::jobs::{
    EnqueueDueDeletions, delete_due_objects_job, enqueue_due_deletions_job,
};
use ats_core::repo::object_deletions::{self, DeletionReason, Due, DueClock, NewDeletion};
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
