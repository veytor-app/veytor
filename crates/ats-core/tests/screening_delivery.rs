//! Outbound delivery of screening messages against PostgreSQL (async screening spec §7.7, §7.8,
//! §7.13; ADR 0018 A4, A9).

mod screening_support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ats_core::ids::{CandidateId, OrganizationId};
use ats_core::messaging::delivery::{Outcome, Settings, deliver};
use ats_core::messaging::inbound::{Account, Content, InboundEvent, Received, Services, receive};
use ats_core::messaging::session::Digit;
use ats_core::messaging::turns::{handle, sweep, sweep_all};
use ats_core::messaging::{
    AudioMedia, Capabilities, ChannelAccount, ChannelKind, MediaError, MediaRef, MessagingChannel,
    OutboundMessage, SendFailure, SendResult, WindowDecision,
};
use ats_core::privacy::registry::{CandidateRef, CurrentKeys, PROVIDERS};
use ats_core::queue::MessageDeliveryInput;
use ats_core::secret::Secret;
use ats_core::storage::BoxFuture;
use ats_core::testing::fake_channel::{FakeChannel, RecordedBody};
use ats_core::testing::tenant_tx;
use jiff::Timestamp;
use screening_support::{Fixture, PHONE, RecordingQueue, RecordingTurns};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::sync::Notify;
use uuid::Uuid;

const LOCK: Duration = Duration::from_secs(5);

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
        Self::start_with(kind, false).await
    }

    /// `enrolled`: the candidate proved the number before the session started.
    async fn start_with(kind: ChannelKind, enrolled: bool) -> Self {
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
        if enrolled {
            fixture
                .run(
                    "UPDATE candidates SET phone_enrolled_at = now(),
                         phone_enrollment_seq = nextval('identity_order_seq')",
                )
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
            resumes: ats_core::testing::resumes::unread_hooks(),
        }
    }

    async fn deliver(&self, message: Uuid) -> Outcome {
        self.deliver_on(message, &Instant::now).await
    }

    async fn deliver_on(
        &self,
        message: Uuid,
        monotonic: &(dyn Fn() -> Instant + Send + Sync),
    ) -> Outcome {
        self.deliver_over(message, Arc::new(self.channel.clone()), monotonic)
            .await
    }

    async fn deliver_over(
        &self,
        message: Uuid,
        channel: Arc<dyn MessagingChannel>,
        monotonic: &(dyn Fn() -> Instant + Send + Sync),
    ) -> Outcome {
        let channels = [channel];
        let settings = Settings {
            session: self.services(),
            channels: &channels,
            secret_keys: Some(&self.fixture.secret_keys),
            public_origin: "https://jobs.example.test",
            reply_days: 7,
            lock_timeout: Duration::from_secs(5),
            monotonic,
        };
        let input = MessageDeliveryInput {
            organization_id: self.fixture.org.as_uuid(),
            message_id: message,
        };
        deliver(&self.fixture.pool, &settings, input).await.unwrap()
    }

    /// A reply sent now, as the provider stamps it.
    async fn reply(&self, id: &str, text: &str, button: Option<Digit>) -> Received {
        self.reply_to(id, text, button, None).await
    }

    async fn reply_to(
        &self,
        id: &str,
        text: &str,
        button: Option<Digit>,
        context: Option<&str>,
    ) -> Received {
        let content = Content::Text(Secret::new(text.to_owned()));
        self.arrive(id, content, button, context).await
    }

    async fn arrive(
        &self,
        id: &str,
        content: Content,
        button: Option<Digit>,
        context: Option<&str>,
    ) -> Received {
        let account = Account {
            id: ats_core::ids::ChannelAccountId::from_uuid(
                self.fixture
                    .uuid("SELECT id FROM messaging_channel_accounts")
                    .await,
            ),
            channel: self.channel.kind(),
            verification_revision: 1,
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
                content,
                context_id: context.map(|id| Secret::new(id.to_owned())),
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

    /// The provider has `message`, and the result of the send is not written yet.
    async fn in_flight(&self, message: Uuid, claimed_ago: &str) {
        self.fixture
            .run(&format!(
                "UPDATE messaging_messages SET delivery_status = 'sending', attempts = 1,
                     claim_token = gen_random_uuid(),
                     claimed_until = now() - interval '1 second',
                     first_claimed_at = now() - interval '{claimed_ago}'
                 WHERE id = '{message}'"
            ))
            .await;
    }

    /// An enrolled WhatsApp session whose first re-prompt is pending.
    async fn reprompted() -> (Self, Uuid) {
        let world = Self::start_with(ChannelKind::Whatsapp, true).await;
        assert_eq!(world.deliver(world.opening).await, Outcome::Sent);
        world.reply("wamid.what", "what?", None).await;
        let reprompt = world.newest("opening").await;
        assert_ne!(reprompt, world.opening);
        (world, reprompt)
    }

    async fn stored(&self, message: Uuid) -> String {
        self.text(&format!(
            "SELECT role || ' ' || counted || ' ' || held FROM messaging_messages
             WHERE id = '{message}'"
        ))
        .await
    }

    /// The next write of the `status` of a message fails, once. A sequence counts the tries:
    /// a rollback does not take it back.
    async fn fail_one_write(&self, status: &str) {
        for sql in [
            "CREATE SEQUENCE one_failure",
            "CREATE FUNCTION fail_once() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS
             $$ BEGIN IF nextval('one_failure') = 1 THEN RAISE 'injected'; END IF; RETURN NEW; END $$",
            &format!(
                "CREATE TRIGGER fail_once BEFORE UPDATE ON messaging_messages FOR EACH ROW
                 WHEN (NEW.delivery_status = '{status}') EXECUTE FUNCTION fail_once()"
            ),
        ] {
            self.fixture.run(sql).await;
        }
    }

    /// The reply deadline is at least 23 hours away.
    async fn deadline_was_moved(&self) -> bool {
        self.fixture
            .count(
                "SELECT count(*) FROM messaging_sessions
                 WHERE reply_due_at > now() + interval '23 hours'",
            )
            .await
            == 1
    }

    async fn deadline_is_close(&self) {
        self.fixture
            .run("UPDATE messaging_sessions SET reply_due_at = now() + interval '5 seconds'")
            .await;
    }

    async fn openings(&self) -> i64 {
        self.fixture
            .count("SELECT count(*) FROM messaging_messages WHERE role = 'opening'")
            .await
    }

    async fn grants(&self) -> i64 {
        self.fixture
            .count("SELECT count(*) FROM privacy_consents")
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

    /// Delivers the opening, takes the choice and delivers its acknowledgement, leaving the
    /// first question pending.
    async fn choose(&self) {
        self.take_choice().await;
        let acknowledgement = self.newest("consent_ack").await;
        assert_eq!(self.deliver(acknowledgement).await, Outcome::Sent);
    }

    async fn take_choice(&self) {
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
async fn a_request_for_text_that_misses_the_window_is_skipped_without_a_resume() {
    let world = World::start(ChannelKind::Whatsapp).await;
    world.choose().await;
    let question = world.newest("question").await;
    assert_eq!(world.deliver(question).await, Outcome::Sent);
    world
        .arrive("wamid.voice", Content::Audio, None, None)
        .await;
    world
        .fixture
        .run("UPDATE messaging_sessions SET last_inbound_at = now() - interval '24 hours'")
        .await;

    let request = world.newest("text_only").await;
    assert_eq!(world.deliver(request).await, Outcome::Skipped);

    assert_eq!(world.message(request).await, "skipped:window_closed:0");
    assert_eq!(
        world
            .fixture
            .count(
                "SELECT count(*) FROM messaging_messages m, messaging_sessions s
                 WHERE m.role = 'resume' OR s.resume_pending"
            )
            .await,
        0
    );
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

fn stored_id(received: Received) -> Uuid {
    let Received::Stored(id) = received else {
        panic!("the message is stored");
    };
    id
}

#[tokio::test]
async fn a_held_one_that_nothing_binds_never_grants() {
    for context in [None, Some("wamid.another")] {
        let (world, reprompt) = World::reprompted().await;
        world.in_flight(reprompt, "1 minute").await;
        let one = stored_id(world.reply_to("wamid.one", "1", None, context).await);
        assert_eq!(world.stored(one).await, "choice false true");

        assert_eq!(world.deliver(reprompt).await, Outcome::Sent);

        assert_eq!(world.grants().await, 0, "{context:?}");
        assert_eq!(world.status().await, "awaiting_consent");
        assert_eq!(world.stored(one).await, "ignored false false");
        // As on arrival: the choice is asked again.
        assert_eq!(world.openings().await, 3);
    }
}

#[tokio::test]
async fn a_bound_one_held_while_the_reprompt_is_unclaimed_keeps_its_choice() {
    let (world, reprompt) = World::reprompted().await;
    let one = stored_id(world.reply("wamid.one", "1", Some(Digit::One)).await);
    assert_eq!(world.stored(one).await, "choice false true");

    assert_eq!(world.deliver(reprompt).await, Outcome::Sent);

    assert_eq!(world.status().await, "in_question_loop");
    assert_eq!(world.stored(one).await, "choice true false");
    assert_eq!(world.grants().await, 2);
}

#[tokio::test]
async fn a_held_message_older_than_the_claim_belongs_to_the_previous_turn() {
    let world = World::start(ChannelKind::Sms).await;
    world.choose().await;
    let question = world.newest("question").await;
    // The claim is later than the reply: it cannot have seen the question.
    world.in_flight(question, "-1 minute").await;
    let early = stored_id(world.reply("SM.early", "Because.", None).await);

    assert_eq!(world.deliver(question).await, Outcome::Sent);

    assert_eq!(world.stored(early).await, "choice false false");
    assert_eq!(
        world
            .text(&format!(
                "SELECT (i.turn < q.turn)::text || ' ' || coalesce(i.body, '-')
                 FROM messaging_messages i, messaging_messages q
                 WHERE i.id = '{early}' AND q.id = '{question}'"
            ))
            .await,
        "true Because."
    );
    assert!(world.turns.enqueued.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_held_yes_is_asked_again() {
    let (world, reprompt) = World::reprompted().await;
    world.in_flight(reprompt, "1 minute").await;
    let yes = stored_id(world.reply("wamid.yes", "yes", None).await);

    assert_eq!(world.deliver(reprompt).await, Outcome::Sent);

    assert_eq!(world.stored(yes).await, "ignored false false");
    assert_eq!(world.openings().await, 3);
    assert_eq!(world.grants().await, 0);
}

#[tokio::test]
async fn concurrent_deliveries_send_once() {
    let world = World::start(ChannelKind::Sms).await;
    let (first, second) = tokio::join!(world.deliver(world.opening), world.deliver(world.opening));
    assert!(
        [first, second].contains(&Outcome::Sent),
        "{first:?} {second:?}"
    );
    assert_eq!(world.channel.sends().len(), 1);
}

#[tokio::test]
async fn a_claim_too_old_to_send_sends_nothing() {
    let world = World::start(ChannelKind::Sms).await;
    // Every reading of this clock is a minute later than the one before.
    let start = Instant::now();
    let reads = AtomicU64::new(0);
    let slow = || start + Duration::from_secs(60 * reads.fetch_add(1, Ordering::SeqCst));
    let outcome = world.deliver_on(world.opening, &slow).await;
    assert_eq!(outcome, Outcome::Retry);
    assert!(world.channel.sends().is_empty());
}

#[tokio::test]
async fn a_question_claimed_before_a_stop_is_sent_at_most_once() {
    let world = World::start(ChannelKind::Sms).await;
    world.choose().await;
    let question = world.newest("question").await;
    world.in_flight(question, "1 minute").await;
    world.reply("SM.stop", "STOP", None).await;
    assert_eq!(world.status().await, "opted_out");

    assert_ne!(world.deliver(question).await, Outcome::Sent);
    assert!(
        world
            .message(question)
            .await
            .starts_with("skipped:session_ended")
    );
    // The opening and the acknowledgement only.
    assert_eq!(world.channel.sends().len(), 2);
}

/// Erases the candidate while the provider takes the message.
struct ErasesDuringSend {
    inner: FakeChannel,
    pool: PgPool,
    org: OrganizationId,
    reference: CandidateRef,
    /// Armed once the erasure has committed, so that the next commit is the result's.
    lose_commit_answer: Option<Arc<AtomicBool>>,
}

impl MessagingChannel for ErasesDuringSend {
    fn kind(&self) -> ChannelKind {
        self.inner.kind()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn send<'a>(
        &'a self,
        account: Option<&'a ChannelAccount>,
        message: &'a OutboundMessage,
        window: WindowDecision,
    ) -> BoxFuture<'a, SendResult> {
        Box::pin(async move {
            let mut tx = tenant_tx(&self.pool, self.org).await;
            let provider = PROVIDERS
                .iter()
                .find(|provider| provider.tables().contains(&"messaging_sessions"))
                .unwrap();
            provider
                .erase(&mut tx, &self.reference, &CurrentKeys::default())
                .await
                .unwrap();
            tx.commit().await.unwrap();
            if let Some(armed) = &self.lose_commit_answer {
                armed.store(true, Ordering::SeqCst);
            }
            self.inner.send(account, message, window).await
        })
    }

    fn fetch_media<'a>(
        &'a self,
        account: &'a ChannelAccount,
        media: &'a MediaRef,
    ) -> BoxFuture<'a, Result<AudioMedia, MediaError>> {
        self.inner.fetch_media(account, media)
    }
}

impl World {
    async fn erases_during_send(&self) -> ErasesDuringSend {
        let candidate = self.fixture.uuid("SELECT id FROM candidates").await;
        ErasesDuringSend {
            inner: self.channel.clone(),
            pool: self.fixture.pool.clone(),
            org: self.fixture.org,
            reference: CandidateRef {
                business_unit_id: self.fixture.unit,
                candidate_id: CandidateId::from_uuid(candidate),
                at: Timestamp::now(),
            },
            lose_commit_answer: None,
        }
    }

    async fn audited_as_sent_after_erasure(&self) -> i64 {
        self.fixture
            .count(
                "SELECT count(*) FROM audit_logs WHERE action = 'messaging.message_sent'
                     AND details::text LIKE '%sent_after_erasure%'",
            )
            .await
    }
}

#[tokio::test]
async fn a_message_erased_during_its_send_is_audited_as_sent_after_erasure() {
    let world = World::start(ChannelKind::Sms).await;
    let channel = world.erases_during_send().await;

    world
        .deliver_over(world.opening, Arc::new(channel), &Instant::now)
        .await;

    assert_eq!(world.channel.sends().len(), 1);
    assert_eq!(world.audited_as_sent_after_erasure().await, 1);
}

trait Wire: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Wire for T {}

/// The server of `options`, over its Unix socket or over TCP.
async fn database(options: &PgConnectOptions) -> Box<dyn Wire> {
    let (host, port) = (options.get_host(), options.get_port());
    let directory = options
        .get_socket()
        .cloned()
        .or_else(|| host.starts_with('/').then(|| PathBuf::from(host)));
    match directory {
        Some(directory) => {
            let socket = directory.join(format!(".s.PGSQL.{port}"));
            Box::new(UnixStream::connect(socket).await.unwrap())
        }
        None => Box::new(TcpStream::connect((host, port)).await.unwrap()),
    }
}

/// Forwards to the database from a socket in `directory`. Once `armed`, the next `COMMIT`
/// reaches the server and the connection closes in place of its answer: the commit applies and
/// the client cannot know.
fn losing_proxy(directory: &Path, server: PgConnectOptions, armed: Arc<AtomicBool>) {
    // The simple query message of sqlx's commit: tag, length, text.
    const COMMIT: &[u8] = b"Q\0\0\0\x0bCOMMIT\0";
    let socket = directory.join(format!(".s.PGSQL.{}", server.get_port()));
    let listener = UnixListener::bind(socket).unwrap();
    tokio::spawn(async move {
        loop {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut server = database(&server).await;
            let armed = Arc::clone(&armed);
            tokio::spawn(async move {
                let (mut up, mut down) = ([0; 8192], [0; 8192]);
                let mut cut = false;
                loop {
                    tokio::select! {
                        read = client.read(&mut up) => {
                            let Ok(read @ 1..) = read else { break };
                            if up[..read].windows(COMMIT.len()).any(|bytes| bytes == COMMIT) {
                                cut = armed.swap(false, Ordering::SeqCst);
                            }
                            if server.write_all(&up[..read]).await.is_err() {
                                break;
                            }
                        }
                        read = server.read(&mut down) => {
                            let Ok(read @ 1..) = read else { break };
                            if cut || client.write_all(&down[..read]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
}

#[tokio::test]
async fn a_lost_commit_answer_audits_an_erased_message_once() {
    let mut world = World::start(ChannelKind::Sms).await;
    let armed = Arc::new(AtomicBool::new(false));
    let options = world.fixture.pool.connect_options().as_ref().clone();
    let directory = tempfile::tempdir().unwrap();
    losing_proxy(directory.path(), options.clone(), Arc::clone(&armed));
    let mut channel = world.erases_during_send().await;
    channel.lose_commit_answer = Some(Arc::clone(&armed));
    // Without TLS, so that the proxy can read the queries.
    let proxied = options
        .socket(directory.path())
        .ssl_mode(PgSslMode::Disable);
    world.fixture.pool = PgPool::connect_with(proxied).await.unwrap();

    world
        .deliver_over(world.opening, Arc::new(channel), &Instant::now)
        .await;

    assert!(!armed.load(Ordering::SeqCst), "a commit's answer was lost");
    assert_eq!(world.channel.sends().len(), 1);
    assert_eq!(world.audited_as_sent_after_erasure().await, 1);
    assert_eq!(
        world.message(world.opening).await,
        "skipped:candidate_erased:1"
    );
}

#[tokio::test]
async fn a_retry_after_a_lost_result_and_an_enrollment_grants_nothing() {
    let world = World::start(ChannelKind::Whatsapp).await;
    // The provider took the opening and the result write was lost.
    world.in_flight(world.opening, "1 minute").await;
    let proof = format!(
        "SELECT proof_issue_seq::text FROM messaging_messages WHERE id = '{}'",
        world.opening
    );
    let before = world.text(&proof).await;
    world
        .fixture
        .run(
            "UPDATE candidates SET phone_enrolled_at = now(),
                 phone_enrollment_seq = nextval('identity_order_seq')",
        )
        .await;

    assert_eq!(world.deliver(world.opening).await, Outcome::Sent);
    world.reply("wamid.one", "1", Some(Digit::One)).await;

    assert_eq!(world.text(&proof).await, before);
    assert_eq!(world.status().await, "in_question_loop");
    assert_eq!(world.grants().await, 0);
}

/// A provider that is slow to answer a send, and then accepts or refuses the message for good.
struct AnswersLate {
    inner: FakeChannel,
    refuse: bool,
    sending: Arc<Notify>,
    answer: Arc<Notify>,
}

impl AnswersLate {
    fn new(inner: &FakeChannel, refuse: bool) -> Self {
        Self {
            inner: inner.clone(),
            refuse,
            sending: Arc::new(Notify::new()),
            answer: Arc::new(Notify::new()),
        }
    }
}

impl MessagingChannel for AnswersLate {
    fn kind(&self) -> ChannelKind {
        self.inner.kind()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn send<'a>(
        &'a self,
        account: Option<&'a ChannelAccount>,
        message: &'a OutboundMessage,
        window: WindowDecision,
    ) -> BoxFuture<'a, SendResult> {
        Box::pin(async move {
            self.sending.notify_one();
            self.answer.notified().await;
            if self.refuse {
                return Err(SendFailure::Permanent { code: "refused" });
            }
            self.inner.send(account, message, window).await
        })
    }

    fn fetch_media<'a>(
        &'a self,
        account: &'a ChannelAccount,
        media: &'a MediaRef,
    ) -> BoxFuture<'a, Result<AudioMedia, MediaError>> {
        self.inner.fetch_media(account, media)
    }
}

impl World {
    /// A session whose window closed on its first question: the reminder to reply is pending.
    async fn reminding() -> (Self, Uuid) {
        let world = Self::start(ChannelKind::Whatsapp).await;
        world.choose().await;
        world
            .fixture
            .run("UPDATE messaging_sessions SET last_inbound_at = now() - interval '24 hours'")
            .await;
        let question = world.newest("question").await;
        assert_eq!(world.deliver(question).await, Outcome::Skipped);
        let reminder = world.newest("resume").await;
        (world, reminder)
    }

    /// The candidate writes, and the turn job of that message runs.
    async fn reply_and_take_the_turn(&self) {
        self.reply("wamid.back", "I am here", None).await;
        let jobs = self.turns.enqueued.lock().unwrap().clone();
        for job in jobs {
            handle(&self.fixture.pool, &self.services(), LOCK, job)
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn a_reminder_in_flight_when_the_candidate_replies_is_not_sent_again() {
    let (world, reminder) = World::reminding().await;
    world.in_flight(reminder, "1 minute").await;

    world.reply_and_take_the_turn().await;

    assert_eq!(world.deliver(reminder).await, Outcome::Skipped);
    assert_eq!(world.message(reminder).await, "skipped:window_closed:1");
    let question = world.newest("question").await;
    assert_eq!(world.deliver(question).await, Outcome::Sent);
    assert_eq!(world.status().await, "in_question_loop");
}

#[tokio::test]
async fn a_reminder_that_fails_after_the_candidate_replied_does_not_end_the_session() {
    let (world, reminder) = World::reminding().await;
    let channel = AnswersLate::new(&world.channel, true);
    let (sending, answer) = (Arc::clone(&channel.sending), Arc::clone(&channel.answer));

    let (outcome, ()) = tokio::join!(
        world.deliver_over(reminder, Arc::new(channel), &Instant::now),
        async {
            sending.notified().await;
            world.reply_and_take_the_turn().await;
            answer.notify_one();
        }
    );

    assert_eq!(outcome, Outcome::Failed);
    assert_eq!(world.message(reminder).await, "failed:send_failed:1");
    assert_eq!(world.status().await, "in_question_loop");
}

/// The owed message of a disabled account ends in its claim, so it cannot fill the sweep's batch
/// for good (ADR 0018 A4).
#[tokio::test]
async fn owed_messages_of_a_disabled_account_do_not_block_other_deliveries() {
    let world = World::start(ChannelKind::Whatsapp).await;
    world.choose().await;
    world.reply("wamid.stop", "STOP", None).await;
    let acknowledgement = world.newest("opt_out_ack").await;
    world.fixture.sms_account().await;
    // The second candidate of the unit takes the same number.
    world
        .fixture
        .run("UPDATE candidates SET phone = NULL, phone_digest = NULL")
        .await;
    let application = world.fixture.application("b@example.test").await;
    world.fixture.questions_once(application).await;
    let lost = world
        .fixture
        .start(&world.queue, application, ChannelKind::Sms, true)
        .await
        .unwrap()
        .opening;
    world
        .fixture
        .run(&format!(
            "INSERT INTO messaging_messages
             SELECT (jsonb_populate_record(m,
                 jsonb_build_object('id', gen_random_uuid()))).*
             FROM messaging_messages m, generate_series(1, 199)
             WHERE m.id = '{acknowledgement}'"
        ))
        .await;
    world
        .fixture
        .run(
            "UPDATE messaging_messages SET updated_at = now() - CASE role
                 WHEN 'opt_out_ack' THEN interval '2 hours' ELSE interval '1 hour' END",
        )
        .await;
    world
        .fixture
        .run("UPDATE messaging_channel_accounts SET status = 'disabled' WHERE kind = 'whatsapp'")
        .await;
    let sweep_now = || async {
        world.queue.enqueued.lock().unwrap().clear();
        sweep(
            &world.fixture.pool,
            &world.services(),
            LOCK,
            world.fixture.org,
            Timestamp::now(),
        )
        .await
        .unwrap();
        world.queue.enqueued.lock().unwrap().clone()
    };

    for input in sweep_now().await {
        assert_eq!(world.deliver(input.message_id).await, Outcome::Skipped);
    }
    assert_eq!(
        world.message(acknowledgement).await,
        "skipped:session_ended:0"
    );
    let recovered = sweep_now().await;
    assert_eq!(
        recovered
            .iter()
            .map(|input| input.message_id)
            .collect::<Vec<_>>(),
        [lost]
    );
}

/// A stop that reaches the number while the session starts ends it, and frees the application
/// for another channel.
#[tokio::test]
async fn a_suppressed_opening_ends_the_session_as_opted_out() {
    let world = World::start(ChannelKind::Whatsapp).await;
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
    assert_eq!(world.status().await, "opted_out");
    assert_eq!(
        world
            .fixture
            .count(
                "SELECT count(*) FROM audit_logs
                 WHERE action = 'screening.status_changed'",
            )
            .await,
        1
    );

    let application = world.fixture.uuid("SELECT id FROM applications").await;
    world
        .fixture
        .start(&world.queue, application, ChannelKind::Email, false)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_result_write_that_fails_after_an_accepted_send_is_tried_again() {
    let world = World::start(ChannelKind::Sms).await;
    world.fail_one_write("sent").await;

    assert_eq!(world.deliver(world.opening).await, Outcome::Sent);

    assert_eq!(world.channel.sends().len(), 1);
    assert_eq!(world.message(world.opening).await, "sent:1");
    assert_eq!(world.status().await, "awaiting_consent");
}

/// An answer the provider accepted and Veytor could not read ends the message `failed`; the
/// write of that result is tried again too.
#[tokio::test]
async fn a_result_write_that_fails_after_an_unreadable_answer_is_tried_again() {
    let world = World::start(ChannelKind::Sms).await;
    world.fail_one_write("failed").await;
    let unreadable = SendFailure::Permanent {
        code: "answer_unreadable",
    };
    world.channel.fail_next(1, unreadable);

    assert_eq!(world.deliver(world.opening).await, Outcome::Failed);

    assert_eq!(world.message(world.opening).await, "failed:send_failed:1");
}

#[tokio::test]
async fn an_answer_held_just_before_the_deadline_moves_it() {
    let world = World::start(ChannelKind::Sms).await;
    world.choose().await;
    let question = world.newest("question").await;
    world.in_flight(question, "1 minute").await;
    world.deadline_is_close().await;

    let answer = stored_id(world.reply("SM.answer", "Because.", None).await);

    assert_eq!(world.stored(answer).await, "answer false true");
    assert!(world.deadline_was_moved().await);
}

#[tokio::test]
async fn an_invalid_choice_just_before_the_deadline_moves_it_for_the_reprompt() {
    let world = World::start(ChannelKind::Sms).await;
    assert_eq!(world.deliver(world.opening).await, Outcome::Sent);
    world.deadline_is_close().await;

    world.reply("SM.what", "what?", None).await;

    assert_eq!(world.openings().await, 2);
    assert!(world.deadline_was_moved().await);
}

impl World {
    /// The times the delivery job of `message` was enqueued.
    fn jobs(&self, message: Uuid) -> usize {
        let enqueued = self.queue.enqueued.lock().unwrap();
        enqueued
            .iter()
            .filter(|input| input.message_id == message)
            .count()
    }

    /// The acknowledgement and the first question of a choice just taken.
    async fn chosen(kind: ChannelKind) -> (Self, Uuid, Uuid) {
        let world = Self::start(kind).await;
        world.take_choice().await;
        let acknowledgement = world.newest("consent_ack").await;
        let question = world.newest("question").await;
        assert_eq!(
            (world.jobs(acknowledgement), world.jobs(question)),
            (1, 0),
            "only the acknowledgement is enqueued"
        );
        (world, acknowledgement, question)
    }

    /// The text of the sends after the opening, against the stored messages.
    async fn sent_after_the_opening(&self, messages: &[Uuid]) {
        let sends = self.channel.sends();
        assert_eq!(sends.len(), messages.len() + 1);
        for (send, message) in sends.iter().skip(1).zip(messages) {
            let body = self
                .text(&format!(
                    "SELECT body FROM messaging_messages WHERE id = '{message}'"
                ))
                .await;
            let RecordedBody::Text(text) = &send.body else {
                panic!("free-form");
            };
            // The stored body keeps the link's placeholder.
            let stored = body.split("{link}").next().unwrap();
            assert!(text.starts_with(stored), "{text}");
        }
    }
}

/// The acknowledgement is sent before the first question (spec §7.8), also when the question's
/// job runs early, as the recovery sweep may make it.
#[tokio::test]
async fn the_first_question_waits_for_the_acknowledgement() {
    let (world, acknowledgement, question) = World::chosen(ChannelKind::Whatsapp).await;
    let channel = AnswersLate::new(&world.channel, false);
    let (sending, answer) = (Arc::clone(&channel.sending), Arc::clone(&channel.answer));

    let (outcome, ()) = tokio::join!(
        world.deliver_over(acknowledgement, Arc::new(channel), &Instant::now),
        async {
            sending.notified().await;
            assert_eq!(world.deliver(question).await, Outcome::Nothing);
            assert_eq!(world.message(question).await, "pending:0");
            assert_eq!(world.jobs(question), 0);
            answer.notify_one();
        }
    );

    assert_eq!(outcome, Outcome::Sent);
    assert_eq!(world.jobs(question), 1);
    assert_eq!(world.deliver(question).await, Outcome::Sent);
    world
        .sent_after_the_opening(&[acknowledgement, question])
        .await;
}

#[tokio::test]
async fn a_retried_acknowledgement_holds_the_first_question_until_its_result() {
    let (world, acknowledgement, question) = World::chosen(ChannelKind::Whatsapp).await;
    world.channel.fail_next(1, SendFailure::Retryable);

    assert_eq!(world.deliver(acknowledgement).await, Outcome::Retry);
    assert_eq!(world.jobs(question), 0);
    assert_eq!(world.deliver(question).await, Outcome::Nothing);
    assert_eq!(world.message(question).await, "pending:0");

    assert_eq!(world.deliver(acknowledgement).await, Outcome::Sent);
    assert_eq!(world.jobs(question), 1);
}

/// The window closed before the claim, and no reminder template stands in (spec §7.7).
#[tokio::test]
async fn a_skipped_acknowledgement_releases_the_first_question() {
    let (world, acknowledgement, question) = World::chosen(ChannelKind::Whatsapp).await;
    for sql in [
        "UPDATE messaging_channel_accounts SET templates = templates - 'resume'",
        "UPDATE messaging_sessions SET last_inbound_at = now() - interval '24 hours'",
    ] {
        world.fixture.run(sql).await;
    }

    assert_eq!(world.deliver(acknowledgement).await, Outcome::Skipped);

    assert_eq!(
        world.message(acknowledgement).await,
        "skipped:window_closed:0"
    );
    assert_eq!(world.jobs(question), 1);
}

/// Refused by the provider, or out of attempts before the claim.
#[tokio::test]
async fn a_failed_acknowledgement_releases_the_first_question_once() {
    for exhausted in [false, true] {
        let (world, acknowledgement, question) = World::chosen(ChannelKind::Whatsapp).await;
        if exhausted {
            world
                .fixture
                .run(&format!(
                    "UPDATE messaging_messages SET attempts = 5 WHERE id = '{acknowledgement}'"
                ))
                .await;
        } else {
            world
                .channel
                .fail_next(1, SendFailure::Permanent { code: "refused" });
        }

        assert_eq!(world.deliver(acknowledgement).await, Outcome::Failed);
        assert_eq!(world.deliver(acknowledgement).await, Outcome::Nothing);
        assert_eq!(world.jobs(question), 1);
        assert_eq!(world.deliver(question).await, Outcome::Sent);
        assert_eq!(world.status().await, "in_question_loop");
    }
}

/// A stop, or the end of the session, while the acknowledgement is at the provider.
#[tokio::test]
async fn a_session_that_ends_before_the_acknowledgement_result_releases_no_question() {
    for stop in [true, false] {
        let (world, acknowledgement, question) = World::chosen(ChannelKind::Whatsapp).await;
        let channel = AnswersLate::new(&world.channel, false);
        let (sending, answer) = (Arc::clone(&channel.sending), Arc::clone(&channel.answer));

        let (outcome, ()) = tokio::join!(
            world.deliver_over(acknowledgement, Arc::new(channel), &Instant::now),
            async {
                sending.notified().await;
                if stop {
                    world.reply("wamid.stop", "STOP", None).await;
                } else {
                    world
                        .fixture
                        .run("UPDATE messaging_sessions SET reply_due_at = now() - interval '1 second'")
                        .await;
                    sweep_all(&world.fixture.pool, &world.services(), LOCK)
                        .await
                        .unwrap();
                }
                answer.notify_one();
            }
        );

        assert_eq!(outcome, Outcome::Sent);
        assert_eq!(world.jobs(question), 0);
        assert_eq!(
            world.message(question).await,
            "skipped:session_ended:0",
            "stop: {stop}"
        );
    }
}
