//! Inbound screening messages against PostgreSQL (async screening spec §6, §7.6).

mod screening_support;

use std::time::Duration;

use ats_core::messaging::ChannelKind;
use ats_core::messaging::inbound::{Account, Content, InboundEvent, Received, Services, receive};
use ats_core::secret::Secret;
use ats_core::testing::tenant_tx;
use jiff::Timestamp;
use screening_support::{Fixture, PHONE, RecordingQueue, RecordingTurns};
use uuid::Uuid;

/// The database clock of the opening's first claim.
const CLAIMED: &str = "2026-02-01T09:00:05Z";

struct Conversation {
    fixture: Fixture,
    account: Account,
    delivery: RecordingQueue,
    turns: RecordingTurns,
}

fn at(value: &str) -> Timestamp {
    value.parse().unwrap()
}

impl Conversation {
    /// A started session on `channel` whose opening has not been claimed.
    async fn start(channel: ChannelKind, enrolled: bool) -> Self {
        let fixture = Fixture::new().await;
        match channel {
            ChannelKind::Sms => fixture.sms_account().await,
            _ => fixture.whatsapp_account().await,
        }
        let application = fixture.application("a@example.test").await;
        fixture.questions(application).await;
        if channel == ChannelKind::Whatsapp {
            // The Brazilian pack is one that offers WhatsApp.
            fixture
                .run("UPDATE jobs SET location_country_code = 'BR'")
                .await;
        }
        if enrolled {
            fixture
                .run(
                    "UPDATE candidates SET phone_enrolled_at = now(),
                         phone_enrollment_seq = nextval('identity_order_seq')",
                )
                .await;
        }
        let delivery = RecordingQueue::default();
        fixture
            .start(&delivery, application, channel, true)
            .await
            .unwrap();
        let id: Uuid = fixture
            .uuid("SELECT id FROM messaging_channel_accounts")
            .await;
        Self {
            account: Account {
                id: ats_core::ids::ChannelAccountId::from_uuid(id),
                channel,
            },
            fixture,
            delivery,
            turns: RecordingTurns::default(),
        }
    }

    /// Writes the send result of every pending message, claimed at `claimed`; the provider's ID
    /// of each is its role and turn.
    async fn sent(&self, claimed: &str) {
        let mut tx = self.fixture.begin().await;
        let pending: Vec<(Uuid, String, i32)> = sqlx::query_as(
            "SELECT id, role, turn FROM messaging_messages WHERE delivery_status = 'pending'",
        )
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        for (id, role, turn) in pending {
            let hash = self.fixture.hash_key.message_id_digest(
                self.fixture.org,
                self.account.channel,
                self.account.id,
                &format!("{role}-{turn}"),
            );
            sqlx::query(
                "UPDATE messaging_messages SET delivery_status = 'sent',
                     first_claimed_at = $2::timestamptz, provider_message_hash = $3
                 WHERE id = $1",
            )
            .bind(id)
            .bind(claimed)
            .bind(&hash[..])
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        sqlx::query(
            "UPDATE messaging_sessions SET status = 'awaiting_consent'
             WHERE status = 'initiated'",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn receive(
        &self,
        id: &str,
        text: &str,
        received: &str,
        context: Option<&str>,
    ) -> Received {
        let services = Services {
            hash_key: &self.fixture.hash_key,
            delivery: &self.delivery,
            turns: &self.turns,
            page_key: &self.fixture.page_key,
        };
        let mut tx = tenant_tx(&self.fixture.pool, self.fixture.org).await;
        let outcome = receive(
            &mut tx,
            &services,
            self.account,
            InboundEvent {
                sender: Secret::new(PHONE.to_owned()),
                provider_message_id: Secret::new(id.to_owned()),
                received_at: at(received),
                precision: Duration::from_secs(1),
                content: Content::Text(Secret::new(text.to_owned())),
                context_id: context.map(|id| Secret::new(id.to_owned())),
                button_payload: None,
            },
            at(received),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        outcome
    }

    async fn session(&self) -> String {
        self.fixture
            .text(
                "SELECT status || ' ' || turn || ' ' || ai_review || ' '
                     || coalesce(ai_review_refusal, '-') FROM messaging_sessions",
            )
            .await
    }

    /// Every message as `role turn counted held`, in the order stored.
    async fn inbound(&self) -> Vec<String> {
        let mut tx = self.fixture.begin().await;
        sqlx::query_scalar(
            "SELECT role || ' ' || turn || ' ' || counted || ' ' || held FROM messaging_messages
             WHERE direction = 'inbound' ORDER BY created_at, received_at",
        )
        .fetch_all(&mut *tx)
        .await
        .unwrap()
    }

    async fn count(&self, sql: &str) -> i64 {
        self.fixture.count(sql).await
    }
}

const LEDGER: &str = "SELECT count(*) FROM privacy_consents";

#[tokio::test]
async fn an_unknown_sender_stores_nothing_but_a_stop_is_honoured() {
    let conversation = Conversation::start(ChannelKind::Sms, false).await;
    conversation
        .fixture
        .run("UPDATE messaging_sessions SET status = 'completed', ended_at = now()")
        .await;

    let hello = conversation.receive("a", "hello", CLAIMED, None).await;
    assert_eq!(hello, Received::NoSession);
    assert_eq!(
        conversation
            .count("SELECT count(*) FROM messaging_suppressions")
            .await,
        0
    );

    conversation.receive("b", " Stop ", CLAIMED, None).await;

    assert!(conversation.inbound().await.is_empty());
    assert_eq!(
        conversation
            .count(
                "SELECT count(*) FROM messaging_suppressions
                 WHERE business_unit_id IS NULL AND source = 'keyword'"
            )
            .await,
        1
    );
}

#[tokio::test]
async fn a_text_session_takes_the_choice_and_then_answers() {
    let conversation = Conversation::start(ChannelKind::Sms, true).await;

    conversation.receive("early", "1", CLAIMED, None).await;
    assert_eq!(conversation.session().await, "initiated 1 pending -");

    conversation.sent(CLAIMED).await;
    conversation
        .receive("choice", "1", "2026-02-01T09:01:00Z", None)
        .await;
    // An SMS cannot prove who wrote it: people review, and nothing reaches the ledger.
    assert_eq!(
        conversation.session().await,
        "in_question_loop 2 declined -"
    );
    assert_eq!(conversation.count(LEDGER).await, 0);
    assert_eq!(
        conversation
            .count(
                "SELECT count(*) FROM messaging_messages
                 WHERE delivery_status = 'pending' AND role IN ('consent_ack', 'question')"
            )
            .await,
        2
    );

    // The question is not sent yet: this is the end of what was being written before it.
    conversation
        .receive("late", "and", "2026-02-01T09:01:01Z", None)
        .await;
    conversation.sent("2026-02-01T09:02:00Z").await;
    let first = conversation
        .receive("answer", "Because", "2026-02-01T09:03:00Z", None)
        .await;
    assert!(matches!(first, Received::Stored(_)));
    let again = conversation
        .receive("answer", "Because", "2026-02-01T09:03:00Z", None)
        .await;
    assert_eq!(again, Received::Duplicate);

    assert_eq!(
        conversation.inbound().await,
        [
            "ignored 1 false false",
            "choice 1 true false",
            "choice 1 false false",
            "answer 2 true false",
        ]
    );
    let turns = conversation.turns.enqueued.lock().unwrap().clone();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].turn, 2);
    assert_eq!(conversation.delivery.enqueued.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_reply_that_is_no_choice_is_asked_again_twice() {
    let conversation = Conversation::start(ChannelKind::Sms, false).await;
    for (index, word) in ["yes", "1.", "sim"].into_iter().enumerate() {
        conversation.sent(CLAIMED).await;
        conversation
            .receive(
                word,
                word,
                &format!("2026-02-01T09:0{}:00Z", index + 1),
                None,
            )
            .await;
    }

    assert_eq!(conversation.session().await, "awaiting_consent 3 pending -");
    assert_eq!(
        conversation
            .count("SELECT count(*) FROM messaging_messages WHERE role = 'opening'")
            .await,
        3
    );
    assert_eq!(conversation.count(LEDGER).await, 0);
}

#[tokio::test]
async fn a_bound_one_from_an_enrolled_number_grants_with_our_message_as_evidence() {
    let conversation = Conversation::start(ChannelKind::Whatsapp, true).await;
    conversation.sent(CLAIMED).await;

    conversation
        .receive("unbound", "1", "2026-02-01T09:01:00Z", None)
        .await;
    assert_eq!(conversation.count(LEDGER).await, 0);
    conversation.sent(CLAIMED).await;

    let Received::Stored(choice) = conversation
        .receive("choice", "1", "2026-02-01T09:02:00Z", Some("opening-1"))
        .await
    else {
        panic!("stored");
    };

    assert_eq!(conversation.session().await, "in_question_loop 3 granted -");
    assert_eq!(
        conversation
            .count(&format!(
                "SELECT count(*) FROM privacy_consents WHERE source = 'screening'
                     AND action = 'granted' AND evidence_message_id = '{choice}'"
            ))
            .await,
        2
    );
}

#[tokio::test]
async fn a_bound_one_from_a_number_not_enrolled_is_human_review() {
    let conversation = Conversation::start(ChannelKind::Whatsapp, false).await;
    conversation.sent(CLAIMED).await;

    conversation
        .receive("choice", "1", "2026-02-01T09:02:00Z", Some("opening-1"))
        .await;

    assert_eq!(
        conversation.session().await,
        "in_question_loop 2 declined number_unverified"
    );
    assert_eq!(conversation.count(LEDGER).await, 0);
}

#[tokio::test]
async fn an_unbound_choice_before_the_send_result_is_ignored() {
    let conversation = Conversation::start(ChannelKind::Whatsapp, true).await;
    conversation
        .fixture
        .run(&format!(
            "UPDATE messaging_messages SET delivery_status = 'sending',
                 first_claimed_at = '{CLAIMED}', provider_message_hash = NULL"
        ))
        .await;
    // The provider may have accepted it: without a name for the opening, nothing binds the `1`.
    conversation
        .receive("unbound", "1", "2026-02-01T09:01:00Z", None)
        .await;

    assert_eq!(conversation.session().await, "initiated 1 pending -");
    assert_eq!(conversation.inbound().await, ["ignored 1 false false"]);
}

#[tokio::test]
async fn the_first_message_after_a_resume_is_neither_an_answer_nor_a_choice() {
    let conversation = Conversation::start(ChannelKind::Sms, false).await;
    conversation.sent(CLAIMED).await;
    conversation
        .fixture
        .run("UPDATE messaging_sessions SET resume_pending = true")
        .await;

    conversation
        .receive("back", "1", "2026-02-01T09:01:00Z", None)
        .await;

    assert_eq!(conversation.session().await, "awaiting_consent 1 pending -");
    assert_eq!(conversation.inbound().await, ["resume_reply 1 false false"]);
    assert_eq!(conversation.turns.enqueued.lock().unwrap().len(), 1);
    assert_eq!(
        conversation
            .count("SELECT count(*) FROM messaging_sessions WHERE resume_pending")
            .await,
        0
    );
}

#[tokio::test]
async fn a_stop_ends_the_session_and_suppresses_the_number() {
    let conversation = Conversation::start(ChannelKind::Whatsapp, false).await;

    conversation.receive("stop", "PARAR", CLAIMED, None).await;

    assert_eq!(conversation.session().await, "opted_out 1 pending -");
    assert_eq!(
        conversation
            .count(
                "SELECT count(*) FROM messaging_messages
                 WHERE delivery_status = 'skipped' AND outcome_code = 'session_ended'"
            )
            .await,
        1
    );
    for sql in [
        "SELECT count(*) FROM messaging_suppressions WHERE business_unit_id IS NOT NULL",
        "SELECT count(*) FROM messaging_messages WHERE role = 'opt_out_ack'
             AND delivery_status = 'pending'",
        "SELECT count(*) FROM audit_logs WHERE action = 'screening.status_changed'",
    ] {
        assert_eq!(conversation.count(sql).await, 1, "{sql}");
    }
}
