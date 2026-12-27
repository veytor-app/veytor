//! Inbound screening messages against PostgreSQL (async screening spec §6, §7.6).

mod screening_support;

use std::time::Duration;

use ats_core::country_packs::messaging::MessageKind;
use ats_core::country_packs::{CountryCode, CountryPackRegistry, NoticeLocale, Purpose};
use ats_core::ids::{BusinessUnitId, CandidateId};
use ats_core::messaging::ChannelKind;
use ats_core::messaging::inbound::{Account, Content, InboundEvent, Received, Services, receive};
use ats_core::privacy::consents::ConsentAction;
use ats_core::resumes::hooks::Hooks;
use ats_core::secret::Secret;
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::resumes::RecordingResumeQueue;
use ats_core::testing::{self, tenant_tx};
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
    resumes: RecordingResumeQueue,
}

fn at(value: &str) -> Timestamp {
    value.parse().unwrap()
}

impl Conversation {
    /// A started session on `channel` whose opening has not been claimed.
    async fn start(channel: ChannelKind, enrolled: bool) -> Self {
        Self::start_after(channel, enrolled, None).await
    }

    /// As [`Self::start`], with `before` run before the session starts.
    async fn start_after(channel: ChannelKind, enrolled: bool, before: Option<&str>) -> Self {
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
        if let Some(before) = before {
            fixture.run(before).await;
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
                verification_revision: 1,
            },
            fixture,
            delivery,
            turns: RecordingTurns::default(),
            resumes: RecordingResumeQueue::default(),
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
        let content = Content::Text(Secret::new(text.to_owned()));
        self.receive_content(id, content, received, context).await
    }

    async fn receive_content(
        &self,
        id: &str,
        content: Content,
        received: &str,
        context: Option<&str>,
    ) -> Received {
        let keys = ats_core::testing::digest_keys();
        let services = Services {
            hash_key: &self.fixture.hash_key,
            delivery: &self.delivery,
            turns: &self.turns,
            page_key: &self.fixture.page_key,
            resumes: Hooks {
                keys: &keys,
                queue: &self.resumes,
            },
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
                content,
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

    /// Receives and returns the outcome of a message on `account`, committed.
    async fn receive_on(&self, account: Account, id: &str, text: &str) -> Received {
        let services = Services {
            hash_key: &self.fixture.hash_key,
            delivery: &self.delivery,
            turns: &self.turns,
            page_key: &self.fixture.page_key,
            resumes: ats_core::testing::resumes::unread_hooks(),
        };
        let mut tx = tenant_tx(&self.fixture.pool, self.fixture.org).await;
        let event = InboundEvent {
            sender: Secret::new(PHONE.to_owned()),
            provider_message_id: Secret::new(id.to_owned()),
            received_at: at(CLAIMED),
            precision: Duration::from_secs(1),
            content: Content::Text(Secret::new(text.to_owned())),
            context_id: None,
            button_payload: None,
        };
        let outcome = receive(&mut tx, &services, account, event, at(CLAIMED))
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
    // The opening and the acknowledgement: the delivery of the latter enqueues the question.
    assert_eq!(conversation.delivery.enqueued.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_voice_note_is_ignored_and_a_typed_answer_still_counts() {
    let conversation = Conversation::start(ChannelKind::Whatsapp, false).await;
    conversation.sent(CLAIMED).await;
    conversation
        .receive("choice", "2", "2026-02-01T09:01:00Z", Some("opening-1"))
        .await;
    conversation.sent("2026-02-01T09:02:00Z").await;

    conversation
        .receive_content("voice", Content::Audio, "2026-02-01T09:03:00Z", None)
        .await;
    assert!(conversation.turns.enqueued.lock().unwrap().is_empty());

    conversation
        .receive("typed", "Because", "2026-02-01T09:04:00Z", None)
        .await;
    assert_eq!(
        conversation.inbound().await,
        [
            "choice 1 true false",
            "ignored 2 false false",
            "answer 2 true false",
        ]
    );
    assert_eq!(
        conversation
            .count(
                "SELECT count(*) FROM messaging_messages
                 WHERE role = 'ignored' AND content_kind = 'audio' AND body IS NULL"
            )
            .await,
        1
    );
    assert_eq!(conversation.turns.enqueued.lock().unwrap().len(), 1);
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
    // The grant runs the resume hooks: parses that waited, and what an older grant stored.
    assert_eq!(conversation.resumes.take_purges().len(), 1);
}

/// ADR 0012 section 5: while two versions run together, the stored minimum can be above the
/// pack's, and the guard refuses a grant below it.
#[tokio::test]
async fn a_bound_one_renews_a_grant_below_the_stored_minimum() {
    let conversation = Conversation::start(ChannelKind::Whatsapp, true).await;
    conversation.sent(CLAIMED).await;
    let fixture = &conversation.fixture;
    let unit = BusinessUnitId::from_uuid(
        fixture
            .uuid("SELECT business_unit_id FROM messaging_sessions")
            .await,
    );
    let candidate = CandidateId::from_uuid(
        fixture
            .uuid("SELECT candidate_id FROM messaging_sessions")
            .await,
    );
    for purpose in [Purpose::AiScoring, Purpose::InterviewRecording] {
        append_consent(
            &fixture.pool,
            fixture.org,
            unit,
            candidate,
            purpose,
            ConsentAction::Granted,
            1,
            None,
            at("2026-01-01T00:00:00Z"),
        )
        .await;
    }
    fixture
        .run(
            "INSERT INTO consent_notice_minimums (country_code, purpose, min_version)
             VALUES ('BR', 'ai_scoring', 2), ('BR', 'interview_recording', 2)
             ON CONFLICT (country_code, purpose) DO UPDATE SET min_version = 2",
        )
        .await;
    fixture
        .run("UPDATE business_units SET country_code = 'BR'")
        .await;

    conversation
        .receive("choice", "1", "2026-02-01T09:02:00Z", Some("opening-1"))
        .await;

    assert_eq!(conversation.count(LEDGER).await, 4);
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

#[tokio::test]
async fn a_stop_with_a_period_ends_the_question_loop() {
    let conversation = Conversation::start(ChannelKind::Whatsapp, false).await;
    conversation.sent(CLAIMED).await;
    conversation
        .receive("choice", "2", "2026-02-01T09:01:00Z", Some("opening-1"))
        .await;
    conversation.sent("2026-02-01T09:02:00Z").await;
    assert!(
        conversation
            .session()
            .await
            .starts_with("in_question_loop ")
    );

    conversation
        .receive("stop", "Parar.", "2026-02-01T09:03:00Z", None)
        .await;

    assert!(conversation.session().await.starts_with("opted_out "));
    assert!(conversation.turns.enqueued.lock().unwrap().is_empty());
    for (sql, rows) in [
        ("SELECT count(*) FROM messaging_suppressions", 1),
        (
            "SELECT count(*) FROM messaging_messages WHERE role = 'opt_out_ack'
                 AND delivery_status = 'pending'",
            1,
        ),
        (
            "SELECT count(*) FROM messaging_messages WHERE direction = 'outbound'
                 AND delivery_status = 'pending' AND role <> 'opt_out_ack'",
            0,
        ),
    ] {
        assert_eq!(conversation.count(sql).await, rows, "{sql}");
    }
}

#[tokio::test]
async fn a_stop_with_a_period_from_an_unknown_number_is_honoured() {
    let conversation = Conversation::start(ChannelKind::Sms, false).await;
    conversation
        .fixture
        .run("UPDATE messaging_sessions SET status = 'completed', ended_at = now()")
        .await;

    let outcome = conversation.receive("a", "STOP.", CLAIMED, None).await;

    assert_eq!(outcome, Received::NoSession);
    assert!(conversation.inbound().await.is_empty());
    assert_eq!(
        conversation
            .count("SELECT count(*) FROM messaging_suppressions WHERE source = 'keyword'")
            .await,
        1
    );
}

#[tokio::test]
async fn a_disabled_or_rotated_account_writes_nothing() {
    for change in [
        "status = 'disabled', verification_revision = 2",
        "verification_revision = 2",
    ] {
        let conversation = Conversation::start(ChannelKind::Sms, false).await;
        conversation.sent(CLAIMED).await;
        conversation
            .fixture
            .run(&format!("UPDATE messaging_channel_accounts SET {change}"))
            .await;

        for text in ["2", "STOP"] {
            let outcome = conversation
                .receive_on(conversation.account, text, text)
                .await;
            assert_eq!(outcome, Received::AccountFenced, "{change}");
        }
        // Also without a session.
        conversation
            .fixture
            .run("UPDATE messaging_sessions SET status = 'completed', ended_at = now()")
            .await;
        let outcome = conversation
            .receive_on(conversation.account, "late", "STOP")
            .await;
        assert_eq!(outcome, Received::AccountFenced, "{change}");

        assert!(conversation.inbound().await.is_empty());
        let suppressions = "SELECT count(*) FROM messaging_suppressions";
        assert_eq!(conversation.count(suppressions).await, 0, "{change}");
    }
}

/// A bound `1` of an enrolled candidate after `break_gate`, which the grant gate must refuse.
async fn refused_grant(break_gate: &str) {
    let conversation = Conversation::start(ChannelKind::Whatsapp, true).await;
    conversation.sent(CLAIMED).await;
    conversation.fixture.run(break_gate).await;

    conversation
        .receive("choice", "1", "2026-02-01T09:02:00Z", Some("opening-1"))
        .await;

    assert_eq!(
        conversation.session().await,
        "in_question_loop 2 declined number_unverified",
        "{break_gate}"
    );
    assert_eq!(conversation.count(LEDGER).await, 0, "{break_gate}");
    let acknowledgement = conversation
        .fixture
        .text("SELECT body FROM messaging_messages WHERE role = 'consent_ack'")
        .await;
    let expected = CountryPackRegistry::for_country(CountryCode::parse("BR").unwrap())
        .messaging_files()
        .text(MessageKind::ConsentAckUnverifiedNumber, NoticeLocale::EnUs)
        .unwrap();
    // The first line has no value to fill.
    let first = expected.lines().next().unwrap().split('{').next().unwrap();
    assert!(acknowledgement.starts_with(first), "{acknowledgement}");
}

#[tokio::test]
async fn a_lapsed_enrollment_grants_nothing() {
    refused_grant("UPDATE candidates SET phone_enrolled_at = '2024-01-01'").await;
}

#[tokio::test]
async fn a_shared_number_grants_nothing() {
    // Another candidate of the organization, in another unit, holds the number.
    // The copy names its columns: PostgreSQL refuses a value for a generated one.
    refused_grant(
        "DO $$
         DECLARE other uuid; columns text;
         BEGIN
             INSERT INTO business_units
             SELECT (jsonb_populate_record(u, jsonb_build_object('id', gen_random_uuid(),
                 'name', 'Second'))).*
             FROM business_units u
             RETURNING id INTO STRICT other;
             SELECT string_agg(quote_ident(column_name), ', ' ORDER BY ordinal_position)
             INTO columns
             FROM information_schema.columns
             WHERE table_schema = 'public' AND table_name = 'candidates'
                 AND is_generated = 'NEVER';
             EXECUTE format(
                 'INSERT INTO candidates (%1$s) SELECT %1$s FROM (
                      SELECT (jsonb_populate_record(c, jsonb_build_object(
                          ''id'', gen_random_uuid(), ''business_unit_id'', $1))).*
                      FROM candidates c) AS copy',
                 columns) USING other;
         END $$",
    )
    .await;
}

#[tokio::test]
async fn a_proof_older_than_the_enrollment_grants_nothing() {
    refused_grant("UPDATE candidates SET phone_enrollment_seq = nextval('identity_order_seq')")
        .await;
}

#[tokio::test]
async fn a_repeated_opening_carries_the_first_proof() {
    let conversation = Conversation::start(ChannelKind::Whatsapp, true).await;
    conversation.sent(CLAIMED).await;
    conversation
        .receive("what", "what?", "2026-02-01T09:01:00Z", None)
        .await;

    assert_eq!(
        conversation
            .count(
                "SELECT count(*) FROM messaging_messages
                 WHERE role = 'opening' AND proof_issue_seq IS NOT NULL"
            )
            .await,
        2
    );
    assert_eq!(
        conversation
            .count(
                "SELECT count(DISTINCT proof_issue_seq) FROM messaging_messages
                 WHERE role = 'opening'"
            )
            .await,
        1
    );
}

const SCHEDULE_ERASURE: &str = "INSERT INTO privacy_requests
    (id, organization_id, business_unit_id, candidate_id, kind, status, requested_by, due_at,
     execute_after, created_at)
SELECT gen_random_uuid(), organization_id, business_unit_id, id, 'erasure', 'scheduled',
    'candidate', now() + interval '30 days', now() + interval '30 days', now()
FROM candidates";

#[tokio::test]
async fn a_scheduled_erasure_lets_a_bound_one_grant_nothing() {
    let conversation = Conversation::start(ChannelKind::Whatsapp, true).await;
    conversation.sent(CLAIMED).await;
    conversation.fixture.run(SCHEDULE_ERASURE).await;

    conversation
        .receive("choice", "1", "2026-02-01T09:02:00Z", Some("opening-1"))
        .await;

    assert_eq!(conversation.count(LEDGER).await, 0);
    assert_eq!(conversation.inbound().await, ["ignored 1 false false"]);
}

#[tokio::test]
async fn five_messages_count_for_one_answer() {
    let conversation = Conversation::start(ChannelKind::Sms, false).await;
    conversation.sent(CLAIMED).await;
    conversation
        .receive("choice", "2", "2026-02-01T09:01:00Z", None)
        .await;
    conversation.sent("2026-02-01T09:01:30Z").await;

    for nth in 0..6 {
        conversation
            .receive(&format!("m{nth}"), "More.", "2026-02-01T09:02:00Z", None)
            .await;
    }

    assert_eq!(conversation.turns.enqueued.lock().unwrap().len(), 5);
    assert_eq!(
        conversation
            .count(
                "SELECT count(*) FROM messaging_messages
                 WHERE role = 'ignored' AND body IS NULL AND NOT counted"
            )
            .await,
        1
    );
}

#[tokio::test]
async fn a_session_started_during_a_scheduled_erasure_grants_nothing() {
    let conversation =
        Conversation::start_after(ChannelKind::Whatsapp, true, Some(SCHEDULE_ERASURE)).await;
    conversation.sent(CLAIMED).await;

    conversation
        .receive("choice", "1", "2026-02-01T09:02:00Z", Some("opening-1"))
        .await;

    assert_eq!(conversation.count(LEDGER).await, 0);
    assert_eq!(conversation.inbound().await, ["ignored 1 false false"]);
}

#[tokio::test]
async fn a_delivery_from_an_erased_candidates_session_is_ignored_by_the_next_one() {
    let conversation = Conversation::start(ChannelKind::Sms, false).await;
    conversation.sent(CLAIMED).await;
    // The first candidate is erased; another on the same number starts.
    conversation
        .fixture
        .run(
            "UPDATE messaging_sessions SET status = 'expired', end_reason = 'candidate_erased',
                 ended_at = now(), recipient_address = NULL, address_hash = NULL",
        )
        .await;
    let erased = conversation.fixture.uuid("SELECT id FROM candidates").await;
    testing::anonymize_candidate(
        &conversation.fixture.pool,
        ats_core::ids::CandidateId::from_uuid(erased),
        at("2026-02-02T09:00:00Z"),
    )
    .await;
    // The provider's IDs below name each message by role and turn.
    conversation
        .fixture
        .run("UPDATE messaging_messages SET provider_message_hash = NULL")
        .await;
    let application = conversation.fixture.application("b@example.test").await;
    conversation.fixture.questions_once(application).await;
    conversation
        .fixture
        .start(&conversation.delivery, application, ChannelKind::Sms, true)
        .await
        .unwrap();
    conversation.sent("2026-02-03T09:00:00Z").await;
    conversation
        .receive("choice", "2", "2026-02-03T09:01:00Z", None)
        .await;
    conversation.sent("2026-02-03T09:02:00Z").await;

    let Received::Stored(old) = conversation
        .receive("old", "An old answer.", "2026-02-01T09:01:00Z", None)
        .await
    else {
        panic!("stored");
    };

    let stored =
        format!("SELECT role || ' ' || counted::text FROM messaging_messages WHERE id = '{old}'");
    assert_eq!(conversation.fixture.text(&stored).await, "ignored false");
    assert!(conversation.turns.enqueued.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_start_and_an_answer_are_the_candidates_activity_and_audit_holds_no_content() {
    let conversation = Conversation::start(ChannelKind::Sms, false).await;
    let activity = "SELECT to_char(last_activity_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
        FROM candidates";
    assert_eq!(
        conversation.fixture.text(activity).await,
        "2026-02-01 09:00:00"
    );
    conversation.sent(CLAIMED).await;
    conversation
        .receive("choice", "2", "2026-02-01T09:01:00Z", None)
        .await;
    conversation.sent("2026-02-01T09:01:30Z").await;
    conversation
        .receive("answer", "answer-canary", "2026-02-01T09:02:00Z", None)
        .await;

    assert_eq!(
        conversation.fixture.text(activity).await,
        "2026-02-01 09:02:00"
    );
    let audit = conversation
        .fixture
        .text("SELECT string_agg(details::text, ' ') FROM audit_logs")
        .await;
    for content in ["answer-canary", PHONE, "@example.test", "Why?"] {
        assert!(!audit.contains(content), "{content}: {audit}");
    }
}

/// The requests for text queued for voice notes, as `turn: body`, oldest turn first.
const REQUESTS: &str = "SELECT coalesce(string_agg(turn || ': ' || body, E'\\n' ORDER BY turn), '')
    FROM messaging_messages WHERE role = 'text_only' AND direction = 'outbound'
    AND delivery_status = 'pending'";

/// Everything a voice note must leave as it is.
const UNMOVED: &str = "SELECT concat_ws(' ', status, turn, reply_due_at,
    (SELECT count(*) FROM messaging_messages WHERE counted),
    (SELECT count(*) FROM privacy_consents)) FROM messaging_sessions";

fn pack_text(kind: MessageKind) -> &'static str {
    CountryPackRegistry::for_country(CountryCode::parse("BR").unwrap())
        .messaging_files()
        .text(kind, NoticeLocale::EnUs)
        .unwrap()
}

impl Conversation {
    async fn voice(&self, id: &str, received: &str) -> Received {
        self.receive_content(id, Content::Audio, received, None)
            .await
    }

    /// A WhatsApp session in the question loop with its first question sent.
    async fn asked() -> Self {
        let conversation = Self::start(ChannelKind::Whatsapp, false).await;
        conversation.sent(CLAIMED).await;
        conversation
            .receive("choice", "2", "2026-02-01T09:01:00Z", Some("opening-1"))
            .await;
        conversation.sent("2026-02-01T09:02:00Z").await;
        conversation
    }

    async fn requests(&self) -> String {
        self.fixture.text(REQUESTS).await
    }
}

#[tokio::test]
async fn a_voice_note_before_the_choice_asks_for_a_button_once_per_turn() {
    let conversation = Conversation::start(ChannelKind::Whatsapp, false).await;
    conversation.sent(CLAIMED).await;
    let before = conversation.fixture.text(UNMOVED).await;

    conversation.voice("v1", "2026-02-01T09:01:00Z").await;
    assert_eq!(
        conversation.voice("v1", "2026-02-01T09:01:00Z").await,
        Received::Duplicate
    );
    conversation.voice("v2", "2026-02-01T09:01:10Z").await;

    let text = pack_text(MessageKind::TextOnlyChoice);
    assert_eq!(conversation.requests().await, format!("1: {text}"));
    assert_eq!(conversation.fixture.text(UNMOVED).await, before);
    assert_eq!(conversation.delivery.enqueued.lock().unwrap().len(), 2);

    // The opening sent again starts a turn, which gets one request of its own.
    conversation
        .receive("yes", "yes", "2026-02-01T09:02:00Z", None)
        .await;
    conversation.sent("2026-02-01T09:03:00Z").await;
    conversation.voice("v3", "2026-02-01T09:04:00Z").await;
    conversation.voice("v4", "2026-02-01T09:04:10Z").await;
    assert_eq!(
        conversation
            .count("SELECT count(*) FROM messaging_messages WHERE role = 'text_only'")
            .await,
        2
    );
}

#[tokio::test]
async fn a_voice_note_to_a_question_asks_for_text_and_the_typed_answer_counts() {
    let conversation = Conversation::asked().await;
    let before = conversation.fixture.text(UNMOVED).await;

    conversation.voice("v1", "2026-02-01T09:03:00Z").await;
    conversation.voice("v2", "2026-02-01T09:03:10Z").await;

    let text = pack_text(MessageKind::TextOnly);
    assert_eq!(conversation.requests().await, format!("2: {text}"));
    assert_eq!(conversation.fixture.text(UNMOVED).await, before);

    // A reply that quotes the request counts for the question, as one that quotes nothing.
    conversation.sent("2026-02-01T09:03:20Z").await;
    conversation
        .receive(
            "typed",
            "Because",
            "2026-02-01T09:04:00Z",
            Some("text_only-2"),
        )
        .await;
    assert_eq!(
        conversation.inbound().await.last().unwrap(),
        "answer 2 true false"
    );
    assert_eq!(conversation.turns.enqueued.lock().unwrap().len(), 1);

    // The next turn gets one again.
    conversation
        .fixture
        .run("UPDATE messaging_sessions SET turn = turn + 1")
        .await;
    conversation.voice("v3", "2026-02-01T09:05:00Z").await;
    assert_eq!(conversation.requests().await, format!("3: {text}"));
}

/// A voice note to a sent question, after `change`, gets nothing back.
async fn unanswered(change: &str) {
    let conversation = Conversation::asked().await;
    conversation.fixture.run(change).await;

    conversation.voice("v1", "2026-02-01T09:03:00Z").await;

    assert_eq!(conversation.requests().await, "", "{change}");
}

#[tokio::test]
async fn a_voice_note_after_the_deadline_gets_nothing() {
    unanswered("UPDATE messaging_sessions SET reply_due_at = '2026-02-01T09:02:59Z'").await;
}

#[tokio::test]
async fn a_voice_note_to_an_ended_session_gets_nothing() {
    unanswered("UPDATE messaging_sessions SET status = 'completed', ended_at = now()").await;
}

#[tokio::test]
async fn a_voice_note_from_a_suppressed_number_gets_nothing() {
    unanswered(
        "INSERT INTO messaging_suppressions
             (organization_id, channel, address_hash, source, created_at)
         SELECT organization_id, channel, address_hash, 'keyword', now()
         FROM messaging_sessions",
    )
    .await;
}

#[tokio::test]
async fn a_voice_note_with_a_scheduled_erasure_gets_nothing() {
    unanswered(SCHEDULE_ERASURE).await;
}

#[tokio::test]
async fn a_voice_note_before_the_prompt_is_sent_and_other_kinds_get_nothing() {
    let conversation = Conversation::start(ChannelKind::Whatsapp, false).await;
    conversation.voice("early", "2026-02-01T09:00:10Z").await;
    conversation.sent(CLAIMED).await;
    conversation
        .receive_content("image", Content::Other, "2026-02-01T09:01:00Z", None)
        .await;
    conversation
        .receive("choice", "2", "2026-02-01T09:02:00Z", Some("opening-1"))
        .await;
    // The first question is still pending.
    conversation.voice("pending", "2026-02-01T09:02:10Z").await;

    assert_eq!(conversation.requests().await, "");
}

#[tokio::test]
async fn two_voice_notes_at_once_queue_one_request() {
    let conversation = Conversation::asked().await;
    let keys = ats_core::testing::digest_keys();
    let services = Services {
        hash_key: &conversation.fixture.hash_key,
        delivery: &conversation.delivery,
        turns: &conversation.turns,
        page_key: &conversation.fixture.page_key,
        resumes: Hooks {
            keys: &keys,
            queue: &conversation.resumes,
        },
    };
    let note = |id: &str| InboundEvent {
        sender: Secret::new(PHONE.to_owned()),
        provider_message_id: Secret::new(id.to_owned()),
        received_at: at("2026-02-01T09:03:00Z"),
        precision: Duration::from_secs(1),
        content: Content::Audio,
        context_id: None,
        button_payload: None,
    };
    let pool = &conversation.fixture.pool;
    let org = conversation.fixture.org;
    let now = at("2026-02-01T09:03:00Z");

    let mut first = tenant_tx(pool, org).await;
    receive(&mut first, &services, conversation.account, note("v1"), now)
        .await
        .unwrap();
    let holder = testing::backend_pid(&mut first).await;
    let second = async {
        let mut tx = tenant_tx(pool, org).await;
        receive(&mut tx, &services, conversation.account, note("v2"), now)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    };
    let release = async {
        testing::until_someone_waits_on(pool, holder).await;
        first.commit().await.unwrap();
    };
    tokio::join!(second, release);

    assert_eq!(
        conversation
            .count("SELECT count(*) FROM messaging_messages WHERE role = 'text_only'")
            .await,
        1
    );
}
