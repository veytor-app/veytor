//! Outbound delivery of screening messages against PostgreSQL (async screening spec §7.7, §7.8,
//! §7.13; ADR 0018 A4, A9).

mod screening_support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use ats_core::messaging::delivery::{Outcome, Settings, deliver};
use ats_core::messaging::inbound::{Account, Content, InboundEvent, Received, Services, receive};
use ats_core::messaging::session::Digit;
use ats_core::messaging::{ChannelKind, MessagingChannel, SendFailure};
use ats_core::queue::MessageDeliveryInput;
use ats_core::secret::Secret;
use ats_core::testing::fake_channel::{FakeChannel, RecordedBody};
use ats_core::testing::tenant_tx;
use jiff::Timestamp;
use screening_support::{Fixture, PHONE, RecordingQueue, RecordingTurns};
use uuid::Uuid;

struct World {
    fixture: Fixture,
    queue: RecordingQueue,
    turns: RecordingTurns,
    channel: FakeChannel,
    session: Uuid,
    opening: Uuid,
}

impl World {
    async fn start(kind: ChannelKind) -> Self {
        let fixture = Fixture::new().await;
        match kind {
            ChannelKind::Sms => fixture.sms_account().await,
            _ => fixture.whatsapp_account().await,
        }
        let application = fixture.application("a@example.test").await;
        fixture.questions(application).await;
        if kind == ChannelKind::Whatsapp {
            fixture
                .run("UPDATE jobs SET location_country_code = 'BR'")
                .await;
        }
        let queue = RecordingQueue::default();
        let started = fixture
            .start(&queue, application, kind, true)
            .await
            .unwrap();
        Self {
            fixture,
            queue,
            turns: RecordingTurns::default(),
            channel: FakeChannel::new(kind),
            session: started.session,
            opening: started.opening,
        }
    }

    fn services(&self) -> Services<'_> {
        Services {
            hash_key: &self.fixture.hash_key,
            delivery: &self.queue,
            turns: &self.turns,
            page_key: &self.fixture.page_key,
        }
    }

    async fn deliver(&self, message: Uuid) -> Outcome {
        let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(self.channel.clone())];
        let settings = Settings {
            session: self.services(),
            channels: &channels,
            secret_keys: Some(&self.fixture.secret_keys),
            public_origin: "https://jobs.example.test",
            reply_days: 7,
            lock_timeout: Duration::from_secs(5),
            monotonic: &Instant::now,
        };
        let input = MessageDeliveryInput {
            organization_id: self.fixture.org.as_uuid(),
            message_id: message,
        };
        deliver(&self.fixture.pool, &settings, input).await.unwrap()
    }

    /// A reply sent now, as the provider stamps it.
    async fn reply(&self, id: &str, text: &str, button: Option<Digit>) -> Received {
        let account = Account {
            id: ats_core::ids::ChannelAccountId::from_uuid(
                self.fixture
                    .uuid("SELECT id FROM messaging_channel_accounts")
                    .await,
            ),
            channel: self.channel.kind(),
        };
        let now = Timestamp::now();
        let mut tx = tenant_tx(&self.fixture.pool, self.fixture.org).await;
        let received = receive(
            &mut tx,
            &self.services(),
            account,
            InboundEvent {
                sender: Secret::new(PHONE.to_owned()),
                provider_message_id: Secret::new(id.to_owned()),
                received_at: now,
                precision: Duration::from_secs(1),
                content: Content::Text(Secret::new(text.to_owned())),
                context_id: None,
                button_payload: button
                    .map(|digit| self.fixture.page_key.choice_payload(self.session, digit)),
            },
            now,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        received
    }

    async fn text(&self, sql: &str) -> String {
        self.fixture.text(sql).await
    }

    async fn status(&self) -> String {
        self.text("SELECT status || coalesce(':' || end_reason, '') FROM messaging_sessions")
            .await
    }

    async fn message(&self, id: Uuid) -> String {
        self.text(&format!(
            "SELECT delivery_status || coalesce(':' || outcome_code, '') || ':' || attempts
             FROM messaging_messages WHERE id = '{id}'"
        ))
        .await
    }

    async fn newest(&self, role: &str) -> Uuid {
        self.fixture
            .uuid(&format!(
                "SELECT id FROM messaging_messages WHERE role = '{role}'
                 ORDER BY turn DESC, created_at DESC LIMIT 1"
            ))
            .await
    }

    /// Delivers the opening and takes the choice, leaving the first question pending.
    async fn choose(&self) {
        assert_eq!(self.deliver(self.opening).await, Outcome::Sent);
        let button = (self.channel.kind() == ChannelKind::Whatsapp).then_some(Digit::Two);
        self.reply("wamid.choice", "2", button).await;
        assert_eq!(self.status().await, "in_question_loop");
    }
}

#[tokio::test]
async fn the_opening_carries_a_link_that_nothing_stores() {
    let world = World::start(ChannelKind::Sms).await;
    assert_eq!(world.deliver(world.opening).await, Outcome::Sent);

    let token = world.fixture.page_key.page_token(world.session);
    let sends = world.channel.sends();
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].recipient, PHONE);
    let RecordedBody::Text(body) = &sends[0].body else {
        panic!("an SMS is free-form");
    };
    assert!(body.contains(&format!(
        "https://jobs.example.test/screening/open#token={}",
        token.expose()
    )));

    assert_eq!(world.message(world.opening).await, "sent:1");
    assert_eq!(world.status().await, "awaiting_consent");
    assert_eq!(
        world
            .fixture
            .count(
                "SELECT count(*) FROM messaging_sessions WHERE opening_sent_at IS NOT NULL
                 AND reply_due_at = opening_sent_at + interval '7 days'
                 AND last_outbound_at = opening_sent_at",
            )
            .await,
        1
    );
    let stored = world
        .text(
            "SELECT coalesce((SELECT string_agg(m::text, ' ') FROM messaging_messages m), '')
                 || (SELECT string_agg(s::text, ' ') FROM messaging_sessions s)
                 || (SELECT string_agg(a::text, ' ') FROM audit_logs a)",
        )
        .await;
    assert!(!stored.contains(token.expose().as_str()));
    assert!(stored.contains("messaging.message_sent"));

    // A second delivery of the same job sends nothing.
    assert_eq!(world.deliver(world.opening).await, Outcome::Nothing);
    assert_eq!(world.channel.sends().len(), 1);
}

#[tokio::test]
async fn the_whatsapp_opening_is_a_template_with_choice_buttons() {
    let world = World::start(ChannelKind::Whatsapp).await;
    assert_eq!(world.deliver(world.opening).await, Outcome::Sent);

    let sends = world.channel.sends();
    let RecordedBody::Template {
        name,
        parameters,
        buttons,
        ..
    } = &sends[0].body
    else {
        panic!("the opening is a template");
    };
    assert_eq!(name, "opening");
    assert!(parameters.iter().any(|p| p.contains("#token=")));
    let payload = |digit| {
        world
            .fixture
            .page_key
            .choice_payload(world.session, digit)
            .expose()
            .clone()
    };
    assert_eq!(buttons, &[payload(Digit::One), payload(Digit::Two)]);
}

#[tokio::test]
async fn a_send_is_tried_five_times_and_then_ends_the_session() {
    let world = World::start(ChannelKind::Sms).await;
    world.channel.fail_next(5, SendFailure::Retryable);
    for attempt in 1..5 {
        assert_eq!(world.deliver(world.opening).await, Outcome::Retry);
        assert_eq!(
            world.message(world.opening).await,
            format!("pending:{attempt}")
        );
    }
    assert_eq!(world.deliver(world.opening).await, Outcome::Failed);
    assert_eq!(world.message(world.opening).await, "failed:send_failed:5");
    assert_eq!(world.status().await, "expired:delivery_failed");
    assert!(world.channel.sends().is_empty());
}

#[tokio::test]
async fn an_opt_out_at_the_provider_suppresses_the_number() {
    let world = World::start(ChannelKind::Sms).await;
    world.channel.opt_out(PHONE);
    assert_eq!(world.deliver(world.opening).await, Outcome::Failed);
    assert_eq!(world.status().await, "opted_out");
    assert_eq!(
        world
            .text("SELECT source FROM messaging_suppressions")
            .await,
        "provider"
    );
}

#[tokio::test]
async fn a_live_claim_is_left_alone_and_an_expired_one_is_taken_over() {
    let world = World::start(ChannelKind::Sms).await;
    world
        .fixture
        .run(
            "UPDATE messaging_messages SET delivery_status = 'sending', attempts = 1,
                 claim_token = gen_random_uuid(), claimed_until = now() + interval '1 minute',
                 first_claimed_at = now() - interval '1 minute'",
        )
        .await;
    assert_eq!(world.deliver(world.opening).await, Outcome::Busy);
    assert!(world.channel.sends().is_empty());

    let first = "SELECT first_claimed_at::text FROM messaging_messages";
    let claimed = world.text(first).await;
    world
        .fixture
        .run("UPDATE messaging_messages SET claimed_until = now() - interval '1 second'")
        .await;
    assert_eq!(world.deliver(world.opening).await, Outcome::Sent);
    assert_eq!(world.message(world.opening).await, "sent:2");
    assert_eq!(world.text(first).await, claimed);
}

#[tokio::test]
async fn an_ended_or_suppressed_session_sends_nothing() {
    let world = World::start(ChannelKind::Sms).await;
    world
        .fixture
        .run(
            "UPDATE messaging_sessions SET status = 'expired', end_reason = 'cancelled',
                 ended_at = now()",
        )
        .await;
    assert_eq!(world.deliver(world.opening).await, Outcome::Skipped);
    assert_eq!(
        world.message(world.opening).await,
        "skipped:session_ended:0"
    );

    let world = World::start(ChannelKind::Sms).await;
    world
        .fixture
        .run(
            "INSERT INTO messaging_suppressions
                 (organization_id, channel, address_hash, source, created_at)
             SELECT organization_id, channel, address_hash, 'keyword', now()
             FROM messaging_sessions",
        )
        .await;
    assert_eq!(world.deliver(world.opening).await, Outcome::Skipped);
    assert_eq!(world.message(world.opening).await, "skipped:suppressed:0");
    assert!(world.channel.sends().is_empty());
}

#[tokio::test]
async fn a_stop_is_acknowledged_after_the_session_ended() {
    let world = World::start(ChannelKind::Whatsapp).await;
    world.choose().await;
    world.reply("wamid.stop", "STOP", None).await;
    let acknowledgement = world.newest("opt_out_ack").await;
    assert_eq!(world.deliver(acknowledgement).await, Outcome::Sent);
}

#[tokio::test]
async fn a_closed_window_sends_a_resume_template_instead() {
    let world = World::start(ChannelKind::Whatsapp).await;
    world.choose().await;
    world
        .fixture
        .run("UPDATE messaging_sessions SET last_inbound_at = now() - interval '24 hours'")
        .await;
    let question = world.newest("question").await;
    assert_eq!(world.deliver(question).await, Outcome::Skipped);
    assert_eq!(world.message(question).await, "skipped:window_closed:0");
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM messaging_sessions WHERE resume_pending")
            .await,
        1
    );
    let resume = world.newest("resume").await;
    assert!(
        world
            .queue
            .enqueued
            .lock()
            .unwrap()
            .iter()
            .any(|input| input.message_id == resume)
    );
    assert_eq!(world.deliver(resume).await, Outcome::Sent);
    let sends = world.channel.sends();
    assert!(matches!(
        &sends.last().unwrap().body,
        RecordedBody::Template { name, buttons, .. } if name == "resume" && buttons.is_empty()
    ));
}

#[tokio::test]
async fn an_answer_that_beats_its_prompts_result_is_held_and_then_counted() {
    let world = World::start(ChannelKind::Sms).await;
    world.choose().await;
    let question = world.newest("question").await;
    // The provider took the question and the answer came back before the result was written.
    world
        .fixture
        .run(&format!(
            "UPDATE messaging_messages SET delivery_status = 'sending', attempts = 1,
                 claim_token = gen_random_uuid(), claimed_until = now() - interval '1 second',
                 first_claimed_at = now() - interval '1 minute'
             WHERE id = '{question}'"
        ))
        .await;
    let Received::Stored(answer) = world.reply("SM.answer", "Because.", None).await else {
        panic!("the answer is stored");
    };
    let held =
        format!("SELECT held::text || counted::text FROM messaging_messages WHERE id = '{answer}'");
    assert_eq!(world.text(&held).await, "truefalse");
    assert!(world.turns.enqueued.lock().unwrap().is_empty());

    assert_eq!(world.deliver(question).await, Outcome::Sent);
    assert_eq!(world.text(&held).await, "falsetrue");
    let turns = world.turns.enqueued.lock().unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].trigger_message_id, answer);
}

#[tokio::test]
async fn a_button_choice_that_beats_the_openings_result_is_applied_when_it_is_written() {
    let world = World::start(ChannelKind::Whatsapp).await;
    world
        .fixture
        .run(
            "UPDATE messaging_messages SET delivery_status = 'sending', attempts = 1,
                 claim_token = gen_random_uuid(), claimed_until = now() - interval '1 second',
                 first_claimed_at = now() - interval '1 minute'",
        )
        .await;
    world.reply("wamid.early", "2", Some(Digit::Two)).await;
    assert_eq!(world.status().await, "initiated");

    assert_eq!(world.deliver(world.opening).await, Outcome::Sent);
    assert_eq!(world.status().await, "in_question_loop");
    world.newest("question").await;
}
