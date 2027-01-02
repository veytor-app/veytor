//! Erasure racing an inbound message (async screening spec §9 S1b): whichever takes the
//! candidate lock first, no text of the message remains once erasure has committed.

mod screening_support;

use std::time::Duration;

use ats_core::ids::{CandidateId, ChannelAccountId};
use ats_core::messaging::ChannelKind;
use ats_core::messaging::inbound::{Account, Content, InboundEvent, Received, Services, receive};
use ats_core::privacy::registry::{CandidateRef, CurrentKeys, PROVIDERS};
use ats_core::repo;
use ats_core::secret::Secret;
use ats_core::tenancy::TenantTx;
use ats_core::testing::{self, tenant_tx};
use jiff::Timestamp;
use screening_support::{Fixture, PHONE, RecordingQueue, RecordingTurns};

struct Race {
    fixture: Fixture,
    queue: RecordingQueue,
    turns: RecordingTurns,
    account: Account,
    reference: CandidateRef,
}

impl Race {
    async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.sms_account().await;
        let application = fixture.application("a@example.test").await;
        fixture.questions(application).await;
        let queue = RecordingQueue::default();
        fixture
            .start(&queue, application, ChannelKind::Sms, true)
            .await
            .unwrap();
        // The opening was sent, so a reply is stored with its text.
        fixture
            .run(
                "UPDATE messaging_messages SET delivery_status = 'sent',
                     first_claimed_at = now() - interval '1 hour'",
            )
            .await;
        fixture
            .run("UPDATE messaging_sessions SET status = 'awaiting_consent'")
            .await;
        let account = Account {
            id: ChannelAccountId::from_uuid(
                fixture
                    .uuid("SELECT id FROM messaging_channel_accounts")
                    .await,
            ),
            channel: ChannelKind::Sms,
            verification_revision: 1,
        };
        let reference = CandidateRef {
            business_unit_id: fixture.unit,
            candidate_id: CandidateId::from_uuid(fixture.uuid("SELECT id FROM candidates").await),
            at: Timestamp::now(),
        };
        Self {
            fixture,
            queue,
            turns: RecordingTurns::default(),
            account,
            reference,
        }
    }

    async fn receive(&self, tx: &mut TenantTx) -> Received {
        let services = Services {
            hash_key: &self.fixture.hash_key,
            secret_keys: Some(&self.fixture.secret_keys),
            delivery: &self.queue,
            turns: &self.turns,
            page_key: &self.fixture.page_key,
            resumes: ats_core::testing::resumes::unread_hooks(),
        };
        let now = Timestamp::now();
        let event = InboundEvent {
            sender: Secret::new(PHONE.to_owned()),
            provider_message_id: Secret::new("SM.canary".to_owned()),
            received_at: now,
            precision: Duration::from_secs(1),
            content: Content::Text(Secret::new("body-canary".to_owned())),
            context_id: None,
            button_payload: None,
        };
        receive(tx, &services, self.account, event, now)
            .await
            .unwrap()
    }

    /// Locks the candidate as the erasure flow does, then erases.
    async fn erase(&self, tx: &mut TenantTx) {
        let CandidateRef {
            business_unit_id: unit,
            candidate_id: candidate,
            ..
        } = self.reference;
        repo::candidates::get_for_update(tx, unit, candidate)
            .await
            .unwrap()
            .unwrap();
        let provider = PROVIDERS
            .iter()
            .find(|provider| provider.tables().contains(&"messaging_sessions"))
            .unwrap();
        provider
            .erase(tx, &self.reference, &CurrentKeys::default())
            .await
            .unwrap();
    }

    async fn no_canary(&self) {
        let stored = testing::snapshot(&self.fixture.pool, "messaging_messages").await;
        assert!(!format!("{stored:?}").contains("canary"), "{stored:?}");
    }
}

#[tokio::test]
async fn erasure_that_waits_for_a_receive_removes_what_it_stored() {
    let race = Race::new().await;
    let mut receiving = tenant_tx(&race.fixture.pool, race.fixture.org).await;
    assert!(matches!(
        race.receive(&mut receiving).await,
        Received::Stored(_)
    ));

    let holder = testing::backend_pid(&mut receiving).await;
    let erasure = async {
        let mut tx = tenant_tx(&race.fixture.pool, race.fixture.org).await;
        race.erase(&mut tx).await;
        tx.commit().await.unwrap();
    };
    let release = async {
        testing::until_someone_waits_on(&race.fixture.pool, holder).await;
        receiving.commit().await.unwrap();
    };
    tokio::join!(erasure, release);

    race.no_canary().await;
}

#[tokio::test]
async fn a_receive_that_waits_for_erasure_stores_nothing() {
    let race = Race::new().await;
    let mut erasing = tenant_tx(&race.fixture.pool, race.fixture.org).await;
    race.erase(&mut erasing).await;

    let holder = testing::backend_pid(&mut erasing).await;
    let receive = async {
        let mut tx = tenant_tx(&race.fixture.pool, race.fixture.org).await;
        let outcome = race.receive(&mut tx).await;
        tx.commit().await.unwrap();
        outcome
    };
    let release = async {
        testing::until_someone_waits_on(&race.fixture.pool, holder).await;
        erasing.commit().await.unwrap();
    };
    let (outcome, ()) = tokio::join!(receive, release);

    assert_eq!(outcome, Received::NoSession);
    race.no_canary().await;
}
