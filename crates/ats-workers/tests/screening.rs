//! Runs a text screening through the production queue adapters and Underway workers, with the
//! fake channel in place of a provider (async screening spec §7.8, §7.9; ADR 0018 A3, A7).

mod common;
#[path = "../../ats-core/tests/screening_support/mod.rs"]
mod screening_support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use ats_core::messaging::inbound::{Account, Content, InboundEvent, Services, receive};
use ats_core::messaging::session::Digit;
use ats_core::messaging::{ChannelKind, MessagingChannel};
use ats_core::queue::{MessageDeliveryInput, MessageDeliveryQueue, ScreeningTurnQueue};
use ats_core::secret::Secret;
use ats_core::testing::fake_channel::FakeChannel;
use ats_core::testing::tenant_tx;
use ats_workers::screening::{
    DELIVER_JOB, EXPIRE_SWEEP_JOB, ScreeningQueues, ScreeningSettings, SweepScreening, TURN_JOB,
};
use ats_workers::{WorkerSettings, Workers};
use jiff::Timestamp;
use screening_support::{Fixture, PHONE};
use sqlx::postgres::PgListener;
use uuid::Uuid;

struct World {
    fixture: Fixture,
    application: Uuid,
    channel: FakeChannel,
    listener: Option<PgListener>,
    turn_debounce: Duration,
}

impl World {
    async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.whatsapp_account().await;
        let application = fixture.application("a@example.test").await;
        fixture.questions(application).await;
        fixture
            .run("UPDATE jobs SET location_country_code = 'BR'")
            .await;
        Self {
            fixture,
            application,
            channel: FakeChannel::new(ChannelKind::Whatsapp),
            listener: None,
            turn_debounce: Duration::ZERO,
        }
    }

    fn settings(&self) -> ScreeningSettings {
        let channel: Arc<dyn MessagingChannel> = Arc::new(self.channel.clone());
        ScreeningSettings {
            upload: Default::default(),
            storage: None,
            gateway: None,
            hash_key: self.fixture.hash_key.clone(),
            page_key: self.fixture.page_key.clone(),
            channels: vec![channel],
            secret_keys: Some(Arc::new(screening_support::secret_keys())),
            public_origin: "https://jobs.example.test".to_owned(),
            reply_days: 7,
            turn_debounce: self.turn_debounce,
            lock_timeout: Duration::from_secs(5),
        }
    }

    /// Starts the workers, listening for every screening task that succeeds.
    async fn workers(&mut self) -> Workers {
        self.workers_with(self.settings()).await
    }

    async fn workers_with(&mut self, settings: ScreeningSettings) -> Workers {
        let workers = Workers::start_with(
            self.fixture.pool.clone(),
            WorkerSettings {
                screening: Some(settings),
                ..WorkerSettings::new(self.fixture.digest_keys.clone())
            },
        )
        .await
        .unwrap();
        common::assert_every_queue_is_supervised(&self.fixture.pool, &workers).await;
        sqlx::raw_sql(
            "CREATE FUNCTION public.test_screening_done() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               PERFORM pg_notify('screening_done', NEW.task_queue_name || ' ' || NEW.id);
               RETURN NEW;
             END $$;
             CREATE TRIGGER test_screening_done AFTER UPDATE OF state ON underway.task
               FOR EACH ROW WHEN (NEW.state = 'succeeded' AND OLD.state <> 'succeeded')
               EXECUTE FUNCTION public.test_screening_done();",
        )
        .execute(&self.fixture.pool)
        .await
        .unwrap();
        let mut listener = PgListener::connect_with(&self.fixture.pool).await.unwrap();
        listener.listen("screening_done").await.unwrap();
        self.listener = Some(listener);
        workers
    }

    /// Waits for the next delivery or turn to succeed, and asserts it is of `queue`. The
    /// scheduled jobs of the workers finish whenever their minute comes, so their notifications
    /// are passed over.
    async fn succeeded(&mut self, queue: &str) {
        let done = self
            .finished(|done, _| [DELIVER_JOB, TURN_JOB].contains(&done))
            .await;
        assert_eq!(done.0, queue);
    }

    /// The queue and ID of the next task to succeed that `wanted` accepts.
    async fn finished(&mut self, wanted: impl Fn(&str, &str) -> bool) -> (String, String) {
        let listener = self.listener.as_mut().unwrap();
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let notification = listener.recv().await.unwrap();
                let (queue, task) = notification.payload().split_once(' ').unwrap();
                if wanted(queue, task) {
                    break (queue.to_owned(), task.to_owned());
                }
            }
        })
        .await
        .expect("a screening task succeeds")
    }

    async fn status(&self) -> String {
        self.fixture
            .text("SELECT status || coalesce(':' || end_reason, '') FROM messaging_sessions")
            .await
    }

    /// A reply committed with its turn trigger on the workers' queues.
    async fn reply(&self, queues: &ScreeningQueues, id: &str, text: &str, button: Option<Digit>) {
        self.send(
            queues,
            id,
            Content::Text(Secret::new(text.to_owned())),
            button,
        )
        .await;
    }

    async fn send(
        &self,
        queues: &ScreeningQueues,
        id: &str,
        content: Content,
        button: Option<Digit>,
    ) {
        let session = self.fixture.uuid("SELECT id FROM messaging_sessions").await;
        let account = Account {
            id: ats_core::ids::ChannelAccountId::from_uuid(
                self.fixture
                    .uuid("SELECT id FROM messaging_channel_accounts")
                    .await,
            ),
            channel: ChannelKind::Whatsapp,
            verification_revision: 1,
        };
        let services = Services {
            hash_key: &self.fixture.hash_key,
            secret_keys: Some(&self.fixture.secret_keys),
            delivery: queues,
            turns: queues,
            page_key: &self.fixture.page_key,
            resumes: ats_core::testing::resumes::unread_hooks(),
        };
        let now = Timestamp::now();
        let mut tx = tenant_tx(&self.fixture.pool, self.fixture.org).await;
        receive(
            &mut tx,
            &services,
            account,
            InboundEvent {
                sender: Secret::new(PHONE.to_owned()),
                provider_message_id: Secret::new(id.to_owned()),
                received_at: now,
                precision: Duration::from_secs(1),
                content,
                context_id: None,
                button_payload: button
                    .map(|digit| self.fixture.page_key.choice_payload(session, digit)),
            },
            now,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn the_workers_run_a_text_screening_to_the_end() {
    let mut world = World::new().await;
    let workers = world.workers().await;
    let queues = workers.screening().unwrap().queues().clone();

    world
        .fixture
        .start(&queues, world.application, ChannelKind::Whatsapp, true)
        .await
        .unwrap();
    world.succeeded(DELIVER_JOB).await;
    assert_eq!(world.status().await, "awaiting_consent");

    // The choice is acknowledged and asks the first question; the answer to it makes a turn that
    // closes the session.
    world
        .reply(&queues, "wamid.choice", "2", Some(Digit::Two))
        .await;
    world.succeeded(DELIVER_JOB).await;
    world.succeeded(DELIVER_JOB).await;
    world.reply(&queues, "wamid.answer", "Because.", None).await;
    world.succeeded(TURN_JOB).await;
    world.succeeded(DELIVER_JOB).await;

    assert_eq!(world.status().await, "completed");
    assert_eq!(world.channel.sends().len(), 4);
    workers.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_short_transcription_deadline_retries_the_only_turn_job() {
    use ats_core::ai::{FakeProvider, SystemClock};
    use ats_core::country_packs::Purpose;
    use ats_core::privacy::consents::ConsentAction;
    use ats_core::storage::{DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore};
    use ats_core::testing::ai_feature::{append_consent, fake_gateway};

    let mut world = World::new().await;
    let root = tempfile::tempdir().unwrap();
    let fake = Arc::new(FakeProvider::new());
    let mut settings = world.settings();
    settings.storage = Some(Arc::new(LocalFsObjectStore::new(
        root.path().to_owned(),
        Secret::new(vec![1; 32]),
        DEFAULT_MAX_OBJECT_BYTES,
        Arc::new(SystemClock),
    )));
    settings.gateway = Some(
        fake_gateway(fake.clone(), Arc::new(SystemClock))
            .with_authorization_pool(world.fixture.pool.clone()),
    );
    let workers = world.workers_with(settings).await;
    let queues = workers.screening().unwrap().queues().clone();
    world
        .fixture
        .start(&queues, world.application, ChannelKind::Whatsapp, true)
        .await
        .unwrap();
    world.succeeded(DELIVER_JOB).await;
    world
        .reply(&queues, "wamid.choice", "2", Some(Digit::Two))
        .await;
    world.succeeded(DELIVER_JOB).await;
    world.succeeded(DELIVER_JOB).await;
    let f = &world.fixture;
    let candidate = ats_core::ids::CandidateId::from_uuid(
        f.uuid("SELECT candidate_id FROM messaging_sessions").await,
    );
    f.run("UPDATE messaging_sessions SET ai_review = 'granted'")
        .await;
    append_consent(
        &f.pool,
        f.org,
        f.unit,
        candidate,
        Purpose::InterviewRecording,
        ConsentAction::Granted,
        1,
        None,
        Timestamp::now(),
    )
    .await;
    // Only the first claim is too short to dispatch. The retry gets the normal deadline.
    sqlx::raw_sql("CREATE SEQUENCE short_claim;
        CREATE FUNCTION short_audio_claim() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            IF nextval('short_claim') = 1 THEN
                NEW.transcription_deadline := clock_timestamp() + interval '30 seconds';
            END IF;
            RETURN NEW;
        END $$;
        CREATE TRIGGER short_audio_claim BEFORE UPDATE OF transcription_deadline ON messaging_messages
            FOR EACH ROW WHEN (OLD.transcription_deadline IS NULL AND NEW.transcription_deadline IS NOT NULL)
            EXECUTE FUNCTION short_audio_claim();
        CREATE FUNCTION notify_retry() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            PERFORM pg_notify('screening_done', 'retry ' || NEW.task_id);
            RETURN NEW;
        END $$;
        CREATE TRIGGER notify_retry AFTER UPDATE OF state ON underway.task_attempt
            FOR EACH ROW WHEN (NEW.state = 'failed') EXECUTE FUNCTION notify_retry();")
        .execute(&f.pool).await.unwrap();
    let bytes = ats_core::ai::ogg::opus_fixture(4, &[("VEYTOR_FAKE_TRANSCRIPT", "answer")]);
    world.channel.serve_media(
        "voice",
        ats_core::messaging::AudioMedia {
            size: bytes.len() as u64,
            bytes,
            media_type: "audio/ogg".to_owned(),
        },
    );
    world
        .send(
            &queues,
            "wamid.voice",
            Content::Audio(Secret::new("voice".to_owned())),
            None,
        )
        .await;
    let (event, task) = world
        .finished(|queue, _| queue == "retry" || queue == TURN_JOB)
        .await;
    assert_eq!(event, "retry");
    assert!(fake.transcribe_requests().is_empty());
    assert_eq!(world.fixture.count("SELECT count(*) FROM messaging_messages WHERE transcript_status = 'pending' AND transcription_deadline IS NULL").await, 1);
    let (_, completed) = world.finished(|queue, _| queue == TURN_JOB).await;
    assert_eq!(completed, task);
    world.succeeded(DELIVER_JOB).await;
    assert_eq!(world.status().await, "completed");
    assert_eq!(fake.transcribe_requests().len(), 1);
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM ai_scoring_audit_logs")
            .await,
        1
    );
    assert_eq!(world.fixture.count("SELECT count(*) FROM messaging_messages WHERE transcript_status = 'done' AND transcript = 'answer'").await, 1);
    let enqueued: i64 =
        sqlx::query_scalar("SELECT count(*) FROM underway.task WHERE task_queue_name = $1")
            .bind(TURN_JOB)
            .fetch_one(&world.fixture.pool)
            .await
            .unwrap();
    assert_eq!(enqueued, 1);
    workers.shutdown().await.unwrap();
}

/// A delayed task notifies nobody when it is due, so the worker has to look for it far more often
/// than once a minute. The bound is far below that minute.
#[tokio::test]
async fn a_delayed_turn_runs_within_seconds_of_becoming_due() {
    let mut world = World::new().await;
    world.turn_debounce = Duration::from_secs(1);
    let workers = world.workers().await;
    let queues = workers.screening().unwrap().queues().clone();
    world
        .fixture
        .start(&queues, world.application, ChannelKind::Whatsapp, true)
        .await
        .unwrap();
    world.succeeded(DELIVER_JOB).await;
    world
        .reply(&queues, "wamid.choice", "2", Some(Digit::Two))
        .await;
    world.succeeded(DELIVER_JOB).await;
    world.succeeded(DELIVER_JOB).await;

    let replied = Instant::now();
    world.reply(&queues, "wamid.answer", "Because.", None).await;
    tokio::time::timeout(Duration::from_secs(15), world.succeeded(TURN_JOB))
        .await
        .expect("the turn runs soon after it is due");

    assert!(
        replied.elapsed() >= world.turn_debounce,
        "a turn never runs before its delay ends"
    );
    workers.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_scheduled_sweep_expires_a_silent_session() {
    let mut world = World::new().await;
    let workers = world.workers().await;
    let jobs = workers.screening().unwrap();
    let queues = jobs.queues().clone();
    world
        .fixture
        .start(&queues, world.application, ChannelKind::Whatsapp, true)
        .await
        .unwrap();
    world.succeeded(DELIVER_JOB).await;
    world
        .fixture
        .run("UPDATE messaging_sessions SET reply_due_at = now() - interval '1 second'")
        .await;

    // The schedule may run the same job at any moment, so wait for the run enqueued here.
    let mut tx = world.fixture.pool.begin().await.unwrap();
    jobs.sweep()
        .enqueue_using(&mut *tx, &SweepScreening {})
        .await
        .unwrap();
    let enqueued: String = sqlx::query_scalar(
        "SELECT id::text FROM underway.task WHERE task_queue_name = $1 AND created_at = now()",
    )
    .bind(EXPIRE_SWEEP_JOB)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    world.finished(|_, task| task == enqueued).await;

    assert_eq!(world.status().await, "expired:no_reply");
    workers.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_producers_delay_a_turn_and_report_a_live_delivery() {
    let world = World::new().await;
    let pool = &world.fixture.pool;
    let queues = ScreeningQueues::build(pool.clone(), Duration::from_secs(10))
        .await
        .unwrap();
    let started = world
        .fixture
        .start(&queues, world.application, ChannelKind::Whatsapp, true)
        .await
        .unwrap();
    let input = MessageDeliveryInput {
        organization_id: world.fixture.org.as_uuid(),
        message_id: started.opening,
    };
    let turn = ats_core::queue::ScreeningTurnInput {
        organization_id: world.fixture.org.as_uuid(),
        session_id: started.session,
        turn: 1,
        trigger_message_id: started.opening,
    };
    let mut connection = pool.acquire().await.unwrap();
    assert!(queues.is_live(&mut connection, &input).await.unwrap());
    ScreeningTurnQueue::enqueue(&queues, &mut connection, &turn)
        .await
        .unwrap();
    let delay: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM delay)::float8 FROM underway.task WHERE task_queue_name = $1",
    )
    .bind(TURN_JOB)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(delay, 10.0);

    sqlx::query("UPDATE underway.task SET state = 'succeeded' WHERE task_queue_name = $1")
        .bind(DELIVER_JOB)
        .execute(pool)
        .await
        .unwrap();
    assert!(!queues.is_live(&mut connection, &input).await.unwrap());
}
