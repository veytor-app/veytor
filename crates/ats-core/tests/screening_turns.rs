//! Turns and the expiry sweep against PostgreSQL (async screening spec §7.9; ADR 0018 A3, A7).

mod screening_support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use ats_core::messaging::delivery::{Settings, deliver};
use ats_core::messaging::inbound::{Account, Content, InboundEvent, Services, receive};
use ats_core::messaging::session::Digit;
use ats_core::messaging::turns::{Swept, commit, handle, plan, sweep};
use ats_core::messaging::{ChannelKind, MessagingChannel};
use ats_core::queue::ScreeningTurnInput;
use ats_core::secret::Secret;
use ats_core::testing::fake_channel::FakeChannel;
use ats_core::testing::tenant_tx;
use jiff::{SignedDuration, Timestamp};
use screening_support::{Fixture, PHONE, RecordingQueue, RecordingTurns};
use uuid::Uuid;

const LOCK: Duration = Duration::from_secs(5);

struct World {
    fixture: Fixture,
    queue: RecordingQueue,
    turns: RecordingTurns,
    channel: FakeChannel,
    session: Uuid,
}

impl World {
    /// A WhatsApp session in the loop, at the first of two questions, everything delivered.
    async fn in_loop() -> Self {
        let fixture = Fixture::new().await;
        fixture.whatsapp_account().await;
        let application = fixture.application("a@example.test").await;
        fixture.questions(application).await;
        fixture
            .run(
                "UPDATE screening_question_sets SET questions = questions || jsonb_build_array(
                     jsonb_build_object('id', gen_random_uuid(), 'text', 'How?', 'criteria',
                         questions->0->'criteria'))",
            )
            .await;
        fixture
            .run("UPDATE jobs SET location_country_code = 'BR'")
            .await;
        let queue = RecordingQueue::default();
        let started = fixture
            .start(&queue, application, ChannelKind::Whatsapp, true)
            .await
            .unwrap();
        let world = Self {
            fixture,
            queue,
            turns: RecordingTurns::default(),
            channel: FakeChannel::new(ChannelKind::Whatsapp),
            session: started.session,
        };
        world.deliver_all().await;
        world.reply("choice", "2", Some(Digit::Two)).await;
        world.deliver_all().await;
        world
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

    async fn deliver_all(&self) {
        let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(self.channel.clone())];
        let settings = Settings {
            session: self.services(),
            channels: &channels,
            secret_keys: Some(&self.fixture.secret_keys),
            public_origin: "https://jobs.example.test",
            reply_days: 7,
            lock_timeout: LOCK,
            monotonic: &Instant::now,
        };
        // A delivery may enqueue the next one, which goes in the same pass.
        let mut next = 0;
        loop {
            let Some(input) = self.queue.enqueued.lock().unwrap().get(next).copied() else {
                break;
            };
            next += 1;
            deliver(&self.fixture.pool, &settings, input).await.unwrap();
        }
    }

    async fn send(&self, id: &str, content: Content, button: Option<Digit>) {
        let account = Account {
            id: ats_core::ids::ChannelAccountId::from_uuid(
                self.fixture
                    .uuid("SELECT id FROM messaging_channel_accounts")
                    .await,
            ),
            channel: ChannelKind::Whatsapp,
            verification_revision: 1,
        };
        let now = Timestamp::now();
        let mut tx = tenant_tx(&self.fixture.pool, self.fixture.org).await;
        receive(
            &mut tx,
            &self.services(),
            account,
            InboundEvent {
                sender: Secret::new(PHONE.to_owned()),
                provider_message_id: Secret::new(id.to_owned()),
                received_at: now,
                precision: Duration::from_secs(1),
                content,
                context_id: None,
                button_payload: button
                    .map(|digit| self.fixture.page_key.choice_payload(self.session, digit)),
            },
            now,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn reply(&self, id: &str, text: &str, button: Option<Digit>) {
        self.send(id, Content::Text(Secret::new(text.to_owned())), button)
            .await;
    }

    fn job(&self, nth: usize) -> ScreeningTurnInput {
        self.turns.enqueued.lock().unwrap()[nth]
    }

    async fn run(&self, job: ScreeningTurnInput) -> bool {
        handle(&self.fixture.pool, &self.services(), LOCK, job)
            .await
            .unwrap()
    }

    async fn sweep(&self, now: Timestamp) -> Swept {
        sweep(
            &self.fixture.pool,
            &self.services(),
            LOCK,
            self.fixture.org,
            now,
        )
        .await
        .unwrap()
    }

    async fn state(&self) -> String {
        self.fixture
            .text(
                "SELECT concat_ws(' ', status, end_reason, current_question_index)
                 FROM messaging_sessions",
            )
            .await
    }

    async fn sent(&self, role: &str) -> i64 {
        self.fixture
            .count(&format!(
                "SELECT count(*) FROM messaging_messages
                 WHERE direction = 'outbound' AND role = '{role}'"
            ))
            .await
    }
}

#[tokio::test]
async fn answers_move_through_the_questions_to_the_closing() {
    let world = World::in_loop().await;

    world.reply("a1", "Because", None).await;
    assert!(world.run(world.job(0)).await);
    assert_eq!(world.state().await, "in_question_loop 1");
    assert_eq!(world.sent("question").await, 2);
    // The turn has advanced.
    assert!(!world.run(world.job(0)).await);
    world.deliver_all().await;

    world.reply("a2", "Like this", None).await;
    assert!(world.run(world.job(1)).await);
    assert_eq!(world.state().await, "completed");
    assert_eq!(world.sent("closing").await, 1);
}

#[tokio::test]
async fn the_last_writer_decides_with_every_message() {
    let world = World::in_loop().await;
    world.reply("a1", "Because", None).await;
    let first = plan(&world.fixture.pool, LOCK, world.job(0))
        .await
        .unwrap()
        .unwrap();
    world.reply("a2", "and more", None).await;

    let services = world.services();
    let committed = commit(&world.fixture.pool, &services, LOCK, first).await;
    assert!(!committed.unwrap());
    assert!(!world.run(world.job(0)).await);
    assert!(world.run(world.job(1)).await);
    assert_eq!(world.sent("question").await, 2);
}

#[tokio::test]
async fn an_ignored_arrival_does_not_stop_a_decision_and_a_stop_does() {
    let world = World::in_loop().await;
    world.reply("a1", "Because", None).await;
    let held = plan(&world.fixture.pool, LOCK, world.job(0))
        .await
        .unwrap()
        .unwrap();
    world.send("image", Content::Other, None).await;
    let services = world.services();
    let committed = commit(&world.fixture.pool, &services, LOCK, held).await;
    assert!(committed.unwrap());
    world.deliver_all().await;

    world.reply("a2", "Like this", None).await;
    let held = plan(&world.fixture.pool, LOCK, world.job(1))
        .await
        .unwrap()
        .unwrap();
    world.reply("stop", "STOP", None).await;
    let services = world.services();
    let committed = commit(&world.fixture.pool, &services, LOCK, held).await;
    assert!(!committed.unwrap());
    assert_eq!(world.sent("closing").await, 0);
}

#[tokio::test]
async fn a_resume_reply_gets_the_current_question_again() {
    let world = World::in_loop().await;
    world
        .fixture
        .run("UPDATE messaging_sessions SET resume_pending = true")
        .await;
    world.reply("back", "hello", None).await;

    assert!(world.run(world.job(0)).await);
    assert_eq!(world.state().await, "in_question_loop 0");
    assert_eq!(world.sent("question").await, 2);
}

#[tokio::test]
async fn the_sweep_expires_a_silent_session_at_its_deadline_and_not_before() {
    let world = World::in_loop().await;
    let day = SignedDuration::from_hours(24);

    let before = world.sweep(Timestamp::now() + day * 6).await;
    assert_eq!(before.expired, 0);
    let after = world.sweep(Timestamp::now() + day * 8).await;
    assert_eq!(after.expired, 1);
    assert_eq!(world.state().await, "expired no_reply 0");
}

/// The candidate answered in time: neither the debounce nor the wait for the next question's
/// send may end the session as silent.
#[tokio::test]
async fn an_answer_just_before_the_deadline_never_ends_as_no_reply() {
    let world = World::in_loop().await;
    world
        .fixture
        .run("UPDATE messaging_sessions SET reply_due_at = now() + interval '5 seconds'")
        .await;
    world.reply("a1", "Because", None).await;
    let after_deadline = Timestamp::now() + SignedDuration::from_mins(1);

    assert_eq!(world.sweep(after_deadline).await.expired, 0);
    assert!(world.run(world.job(0)).await);
    assert_eq!(world.sweep(after_deadline).await.expired, 0);
    assert_eq!(world.state().await, "in_question_loop 1");

    // The next question starts a full reply period.
    world.deliver_all().await;
    let day = SignedDuration::from_hours(24);
    assert_eq!(world.sweep(Timestamp::now() + day * 6).await.expired, 0);
    assert_eq!(world.sweep(Timestamp::now() + day * 8).await.expired, 1);
}

#[tokio::test]
async fn the_sweep_expires_the_sessions_of_a_disabled_account() {
    let world = World::in_loop().await;
    world
        .fixture
        .run("UPDATE messaging_channel_accounts SET status = 'disabled'")
        .await;
    world.reply("a1", "Because", None).await;

    assert_eq!(world.sweep(Timestamp::now()).await.expired, 1);
    assert_eq!(world.state().await, "expired delivery_failed 0");
}

#[tokio::test]
async fn the_sweep_enqueues_a_lost_turn_again() {
    let world = World::in_loop().await;
    world.reply("a1", "Because", None).await;
    plan(&world.fixture.pool, LOCK, world.job(0))
        .await
        .unwrap()
        .unwrap();

    assert_eq!(world.sweep(Timestamp::now()).await.turns, 0);
    let later = Timestamp::now() + SignedDuration::from_mins(6);
    assert_eq!(world.sweep(later).await.turns, 1);
    assert_eq!(world.job(1), world.job(0));
    assert!(world.run(world.job(1)).await);
}

#[tokio::test]
async fn the_sweep_enqueues_a_delivery_that_has_no_task() {
    let world = World::in_loop().await;
    world.reply("a1", "Because", None).await;
    assert!(world.run(world.job(0)).await);
    let message = world.queue.enqueued.lock().unwrap().pop().unwrap();
    let later = Timestamp::now() + SignedDuration::from_mins(16);

    assert_eq!(world.sweep(Timestamp::now()).await.deliveries, 0);
    world.queue.live.lock().unwrap().push(message.message_id);
    assert_eq!(world.sweep(later).await.deliveries, 0);
    world.queue.live.lock().unwrap().clear();
    assert_eq!(world.sweep(later).await.deliveries, 1);
    assert_eq!(world.queue.enqueued.lock().unwrap().last(), Some(&message));
}

#[tokio::test]
async fn a_window_that_closes_before_the_turn_runs_gives_a_resume() {
    let world = World::in_loop().await;
    world.reply("answer", "Because.", None).await;
    world
        .fixture
        .run(
            "UPDATE messaging_sessions
             SET last_inbound_at = last_inbound_at - interval '25 hours'",
        )
        .await;

    assert!(world.run(world.job(0)).await);
    world.deliver_all().await;

    assert_eq!(world.sent("resume").await, 1);
    assert_eq!(
        world
            .fixture
            .count(
                "SELECT count(*) FROM messaging_messages
                 WHERE role = 'question' AND outcome_code = 'window_closed'"
            )
            .await,
        1
    );
}
