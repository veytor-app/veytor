//! Turns and the expiry sweep against PostgreSQL (async screening spec §7.9; ADR 0018 A3, A7).

mod common;
mod screening_support;
mod storage_support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use ats_core::ai::sanitize::sanitize;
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
        Self::with_choice(Digit::Two).await
    }

    async fn with_choice(choice: Digit) -> Self {
        let fixture = Fixture::new().await;
        fixture.whatsapp_account().await;
        let application = fixture.application("a@example.test").await;
        fixture.questions(application).await;
        if choice == Digit::One {
            fixture.run("UPDATE candidates SET phone_enrolled_at = now(), phone_enrollment_seq = nextval('identity_order_seq')").await;
        }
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
        let answer = if choice == Digit::One { "1" } else { "2" };
        world.reply("choice", answer, Some(choice)).await;
        world.deliver_all().await;
        world
    }

    fn services(&self) -> Services<'_> {
        Services {
            hash_key: &self.fixture.hash_key,
            secret_keys: Some(&self.fixture.secret_keys),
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

    async fn consent(&self, action: ats_core::privacy::consents::ConsentAction) {
        let fixture = &self.fixture;
        let candidate = CandidateId::from_uuid(
            fixture
                .uuid("SELECT candidate_id FROM messaging_sessions")
                .await,
        );
        if action == ats_core::privacy::consents::ConsentAction::Granted {
            fixture
                .run("UPDATE messaging_sessions SET ai_review = 'granted'")
                .await;
        }
        ats_core::testing::ai_feature::append_consent(
            &fixture.pool,
            fixture.org,
            fixture.unit,
            candidate,
            ats_core::country_packs::Purpose::InterviewRecording,
            action,
            1,
            None,
            Timestamp::now(),
        )
        .await;
    }

    async fn run_voice(
        &self,
        store: &dyn ObjectStore,
        fake: &Arc<ats_core::ai::FakeProvider>,
    ) -> bool {
        self.run_answer(0, store, fake).await
    }

    async fn run_answer(
        &self,
        index: usize,
        store: &dyn ObjectStore,
        fake: &Arc<ats_core::ai::FakeProvider>,
    ) -> bool {
        let gateway = ats_core::testing::ai_feature::fake_gateway(
            fake.clone(),
            Arc::new(ats_core::ai::SystemClock),
        )
        .with_authorization_pool(self.fixture.pool.clone());
        let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(self.channel.clone())];
        let settings = ats_core::messaging::audio::Settings {
            store: Some(store),
            channels: &channels,
            gateway: Some(&gateway),
            upload: Default::default(),
        };
        ats_core::messaging::turns::handle_audio(
            &self.fixture.pool,
            &self.services(),
            LOCK,
            self.job(index),
            &settings,
        )
        .await
        .unwrap()
    }

    async fn voice(&self, seconds: u32) {
        self.voice_part("voice", seconds, "private-canary").await;
    }

    async fn voice_part(&self, id: &str, seconds: u32, text: &str) {
        let bytes = ats_core::ai::ogg::opus_fixture(seconds, &[("VEYTOR_FAKE_TRANSCRIPT", text)]);
        self.channel.serve_media(
            id,
            ats_core::messaging::AudioMedia {
                size: bytes.len() as u64,
                bytes,
                media_type: "audio/ogg".to_owned(),
            },
        );
        self.send(id, Content::Audio(Secret::new(id.to_owned())), None)
            .await;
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
    assert!(world.queue_idle().await);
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

#[tokio::test]
async fn a_voice_note_without_storage_advances_without_an_upload_intent() {
    let world = World::in_loop().await;
    world.voice(4).await;
    let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(world.channel.clone())];
    let audio = ats_core::messaging::audio::Settings {
        store: None,
        channels: &channels,
        gateway: None,
        upload: Default::default(),
    };
    assert!(
        ats_core::messaging::turns::handle_audio(
            &world.fixture.pool,
            &world.services(),
            LOCK,
            world.job(0),
            &audio
        )
        .await
        .unwrap()
    );
    assert_eq!(world.state().await, "in_question_loop 1");
    assert_eq!(
        world
            .fixture
            .count(
                "SELECT count(*) FROM messaging_messages
        WHERE content_kind = 'audio' AND media_ref IS NULL AND media_object_key IS NULL
        AND media_upload_state IS NULL"
            )
            .await,
        1
    );
}

#[tokio::test]
async fn human_review_stores_the_voice_note_once_and_advances_without_ai() {
    use ats_core::storage::{DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore, ObjectKey, ObjectStore};
    let world = World::in_loop().await;
    let bytes = ats_core::ai::ogg::opus_fixture(4, &[]);
    world.channel.serve_media(
        "voice",
        ats_core::messaging::AudioMedia {
            size: bytes.len() as u64,
            bytes: bytes.clone(),
            media_type: "audio/ogg".to_owned(),
        },
    );
    world
        .send(
            "inbound",
            Content::Audio(Secret::new("voice".to_owned())),
            None,
        )
        .await;
    let root = tempfile::tempdir().unwrap();
    let store = LocalFsObjectStore::new(
        root.path().to_owned(),
        Secret::new(vec![1; 32]),
        DEFAULT_MAX_OBJECT_BYTES,
        Arc::new(ats_core::ai::SystemClock),
    );
    let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(world.channel.clone())];
    let audio = ats_core::messaging::audio::Settings {
        store: Some(&store),
        channels: &channels,
        gateway: None,
        upload: Default::default(),
    };
    let job = world.job(0);
    let services = world.services();
    let run = || {
        ats_core::messaging::turns::handle_audio(&world.fixture.pool, &services, LOCK, job, &audio)
    };
    assert!(run().await.unwrap());
    assert!(!run().await.unwrap());
    let key = ObjectKey::for_organization(
        world.fixture.org.as_uuid(),
        "screening",
        &format!("{}/{}.ogg", world.session, job.trigger_message_id),
    )
    .unwrap();
    assert_eq!(store.get(&key).await.unwrap().bytes, bytes);
    assert_eq!(world.fixture.text("SELECT concat_ws(' ', media_upload_state, media_seconds, transcript_status)
        FROM messaging_messages WHERE content_kind = 'audio' AND media_ref IS NULL AND transcript IS NULL").await,
        "confirmed 4 skipped_no_consent");
    assert_eq!(world.state().await, "in_question_loop 1");
}

#[tokio::test]
async fn a_withdrawal_before_admission_is_audited_even_after_a_regrant() {
    use ats_core::privacy::consents::ConsentAction;
    for regrant in [false, true] {
        let world = World::in_loop().await;
        world.consent(ConsentAction::Granted).await;
        world.voice(4).await;
        world.consent(ConsentAction::Withdrawn).await;
        if regrant {
            world.consent(ConsentAction::Granted).await;
        }
        let fake = Arc::new(ats_core::ai::FakeProvider::new());
        let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
        assert!(world.run_voice(backend.store(), &fake).await);
        assert!(fake.transcribe_requests().is_empty());
        assert!(fake.requests().is_empty());
        for feature in ["screening.transcription", "screening.score"] {
            assert_eq!(world.fixture.count(&format!("SELECT count(*) FROM audit_logs WHERE action = 'ai.skipped_no_consent' AND details->>'feature' = '{feature}'")).await, 1);
        }
        assert_eq!(
            world
                .fixture
                .text("SELECT reason FROM screening_answer_scores")
                .await,
            "no_consent"
        );
        assert_eq!(world.fixture.count("SELECT count(*) FROM messaging_messages WHERE media_upload_state = 'confirmed' AND transcript IS NULL").await, 1);
    }
}

#[tokio::test]
async fn only_a_voice_note_within_the_limit_reaches_the_provider() {
    for (seconds, status, calls) in [(600, "done", 1), (601, "too_long", 0)] {
        let world = World::in_loop().await;
        world
            .consent(ats_core::privacy::consents::ConsentAction::Granted)
            .await;
        world.voice(seconds).await;
        let fake = Arc::new(ats_core::ai::FakeProvider::new());
        let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
        assert!(world.run_voice(backend.store(), &fake).await);
        assert_eq!(fake.transcribe_requests().len(), calls);
        assert_eq!(world.fixture.text("SELECT transcript_status FROM messaging_messages WHERE media_upload_state = 'confirmed'").await, status);
    }
}

#[tokio::test]
async fn a_competing_turn_reuses_the_attempt_and_withdrawal_removes_the_transcript() {
    use ats_core::ai::{FakeProvider, SystemClock, TranscribeStep};
    use ats_core::country_packs::Purpose;
    use ats_core::privacy::consents::ConsentAction;
    use ats_core::storage::{DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore};
    use ats_core::testing::ai_feature::{append_consent, fake_gateway};
    let world = World::in_loop().await;
    let fixture = &world.fixture;
    let candidate = ats_core::ids::CandidateId::from_uuid(
        fixture
            .uuid("SELECT candidate_id FROM messaging_sessions")
            .await,
    );
    fixture
        .run("UPDATE messaging_sessions SET ai_review = 'granted'")
        .await;
    let consent = |action| {
        append_consent(
            &fixture.pool,
            fixture.org,
            fixture.unit,
            candidate,
            Purpose::InterviewRecording,
            action,
            1,
            None,
            Timestamp::now(),
        )
    };
    consent(ConsentAction::Granted).await;
    let bytes = ats_core::ai::ogg::opus_fixture(3, &[("VEYTOR_FAKE_TRANSCRIPT", "private-canary")]);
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
            "voice",
            Content::Audio(Secret::new("voice".to_owned())),
            None,
        )
        .await;
    let root = tempfile::tempdir().unwrap();
    let store = LocalFsObjectStore::new(
        root.path().to_owned(),
        Secret::new(vec![1; 32]),
        DEFAULT_MAX_OBJECT_BYTES,
        Arc::new(SystemClock),
    );
    let fake = Arc::new(FakeProvider::new());
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    fake.script_transcription(TranscribeStep::Gated {
        started: started.clone(),
        release: release.clone(),
    });
    let gateway = fake_gateway(fake.clone(), Arc::new(SystemClock))
        .with_authorization_pool(fixture.pool.clone());
    let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(world.channel.clone())];
    let audio = ats_core::messaging::audio::Settings {
        store: Some(&store),
        channels: &channels,
        gateway: Some(&gateway),
        upload: Default::default(),
    };
    let services = world.services();
    let run =
        |job| ats_core::messaging::turns::handle_audio(&fixture.pool, &services, LOCK, job, &audio);
    let first = run(world.job(0));
    let competing = async {
        started.notified().await;
        world.reply("more", "another part", None).await;
        assert!(run(world.job(1)).await.is_err());
        assert!(run(world.job(1)).await.is_err());
        assert_eq!(fake.transcribe_requests().len(), 1);
        release.notify_one();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(first, competing)
    })
    .await
    .unwrap();
    assert!(!result.unwrap());
    assert!(run(world.job(1)).await.unwrap());
    assert_eq!(fake.transcribe_requests().len(), 1);
    assert_eq!(
        fixture
            .text("SELECT transcript FROM messaging_messages WHERE content_kind = 'audio'")
            .await,
        "private-canary"
    );
    assert_eq!(fixture.count("SELECT count(*) FROM ai_audit_payloads WHERE to_jsonb(ai_audit_payloads)::text LIKE '%private-canary%'").await, 0);
    assert_eq!(fixture.count(&format!("SELECT count(*) FROM ai_audit_payloads WHERE to_jsonb(ai_audit_payloads)::text LIKE '%{}%'", world.session)).await, 1);
    consent(ConsentAction::Withdrawn).await;
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    assert!(
        ats_core::privacy::ai_audit::verify(&mut tx)
            .await
            .unwrap()
            .verified
    );
    tx.commit().await.unwrap();
    check_exports(&world, false).await;
    assert_eq!(fixture.text("SELECT transcript_status FROM messaging_messages WHERE content_kind = 'audio' AND transcript IS NULL AND media_upload_state = 'confirmed'").await, "withdrawn");
}

#[tokio::test]
async fn a_stop_during_an_upload_leaves_a_deletion_and_no_playable_audio() {
    interrupt_upload(Interruption::Stop).await;
}

#[tokio::test]
async fn erasure_during_an_upload_leaves_a_deletion_and_no_playable_audio() {
    interrupt_upload(Interruption::Erasure).await;
}

enum Interruption {
    Stop,
    Erasure,
    BeforeDispatch(bool),
    CompetingPlan,
    LostAfterPut,
    Gate {
        started: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
        lose_after_put: bool,
    },
}

use ats_core::country_packs::CountryPackRegistry;
use ats_core::ids::CandidateId;
use ats_core::privacy::erasure::{Erasure, ErasureStatus, Requester};
use ats_core::privacy::registry::CandidateRef;
use ats_core::storage::{
    BoxFuture, ContentKind, DEFAULT_MAX_OBJECT_BYTES, ErasureReceipt, ObjectContent, ObjectKey,
    ObjectStore, SignedUrl, StorageError, StoredObject,
};

struct GatedStore<'a> {
    world: &'a World,
    store: &'a dyn ObjectStore,
    interruption: Interruption,
}
impl std::fmt::Debug for GatedStore<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GatedStore")
    }
}
impl ObjectStore for GatedStore<'_> {
    fn put<'a>(
        &'a self,
        key: &'a ObjectKey,
        bytes: &'a [u8],
        declared: ContentKind,
    ) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        Box::pin(async move {
            if let Interruption::Gate {
                started,
                release,
                lose_after_put,
            } = &self.interruption
            {
                started.notify_one();
                release.notified().await;
                let object = self.store.put(key, bytes, declared).await?;
                if *lose_after_put {
                    return Err(StorageError::NotFound);
                }
                return Ok(object);
            }
            let object = self.store.put(key, bytes, declared).await?;
            if matches!(self.interruption, Interruption::LostAfterPut) {
                return Err(StorageError::NotFound);
            }
            if matches!(
                self.interruption,
                Interruption::BeforeDispatch(_) | Interruption::CompetingPlan
            ) {
                return Ok(object);
            }
            assert_eq!(self.world.fixture.text("SELECT media_upload_state FROM messaging_messages WHERE content_kind = 'audio'").await, "pending");
            match self.interruption {
                Interruption::Gate { .. }
                | Interruption::CompetingPlan
                | Interruption::BeforeDispatch(_)
                | Interruption::LostAfterPut => unreachable!(),
                Interruption::Stop => self.world.reply("stop", "STOP", None).await,
                Interruption::Erasure => {
                    erase(self.world).await;
                    assert_eq!(self.world.fixture.count(
                        "SELECT count(*) FROM messaging_messages WHERE media_upload_state = 'pending'
                         AND media_object_key IS NOT NULL AND media_upload_start_by IS NOT NULL
                         AND media_upload_until IS NOT NULL AND media_sha256 IS NULL
                         AND media_bytes IS NULL AND media_seconds IS NULL"
                    ).await, 1);
                }
            }
            Ok(object)
        })
    }
    fn get<'a>(&'a self, key: &'a ObjectKey) -> BoxFuture<'a, Result<ObjectContent, StorageError>> {
        Box::pin(async move {
            let content = self.store.get(key).await?;
            if matches!(self.interruption, Interruption::CompetingPlan) {
                let plan = ats_core::messaging::turns::plan(
                    &self.world.fixture.pool,
                    LOCK,
                    self.world.job(0),
                )
                .await
                .unwrap();
                assert!(plan.is_some());
            }
            if let Interruption::BeforeDispatch(correct) = self.interruption {
                if correct {
                    correct_phone(self.world, "+15551239999").await;
                } else {
                    let f = &self.world.fixture;
                    let mut tx = tenant_tx(&f.pool, f.org).await;
                    ats_core::messaging::operations::cancel(
                        &mut tx,
                        f.unit,
                        self.world.session,
                        ats_core::privacy::audit::Actor::User(f.user),
                        None,
                        Timestamp::now(),
                    )
                    .await
                    .unwrap();
                    tx.commit().await.unwrap();
                }
            }
            Ok(content)
        })
    }
    fn head<'a>(&'a self, key: &'a ObjectKey) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        self.store.head(key)
    }
    fn signed_download_url<'a>(
        &'a self,
        key: &'a ObjectKey,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<SignedUrl, StorageError>> {
        self.store.signed_download_url(key, ttl)
    }
    fn delete_permanently<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> BoxFuture<'a, Result<ErasureReceipt, StorageError>> {
        self.store.delete_permanently(key)
    }
    fn check_ready(&self) -> BoxFuture<'_, Result<(), StorageError>> {
        self.store.check_ready()
    }
}

async fn erase(world: &World) {
    let fixture = &world.fixture;
    let erasure = Erasure::new(fixture.pool.clone(), fixture.digest_keys.clone())
        .with_test_profiles(|country| {
            let mut profile = CountryPackRegistry::privacy_profile(country);
            profile.legal_hold_days = 0;
            profile
        });
    erasure.prepare().await.unwrap();
    let candidate = fixture.uuid("SELECT id FROM candidates").await;
    let mut tx = tenant_tx(&fixture.pool, fixture.org).await;
    let receipt = erasure
        .erase(
            &mut tx,
            &CandidateRef {
                business_unit_id: fixture.unit,
                candidate_id: CandidateId::from_uuid(candidate),
                at: Timestamp::now(),
            },
            Requester::Staff(fixture.user),
            None,
        )
        .await
        .unwrap();
    assert_eq!(receipt.status, ErasureStatus::Completed);
    tx.commit().await.unwrap();
}

async fn interrupt_upload(interruption: Interruption) {
    let world = World::in_loop().await;
    let bytes = ats_core::ai::ogg::opus_fixture(4, &[]);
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
            "voice",
            Content::Audio(Secret::new("voice".to_owned())),
            None,
        )
        .await;
    let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
    let store = GatedStore {
        world: &world,
        interruption,
        store: backend.store(),
    };
    let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(world.channel.clone())];
    let audio = ats_core::messaging::audio::Settings {
        store: Some(&store),
        channels: &channels,
        gateway: None,
        upload: Default::default(),
    };
    assert!(
        !ats_core::messaging::turns::handle_audio(
            &world.fixture.pool,
            &world.services(),
            LOCK,
            world.job(0),
            &audio
        )
        .await
        .unwrap()
    );
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM messaging_messages WHERE media_object_key IS NOT NULL")
            .await,
        0
    );
    let key = world
        .fixture
        .text("SELECT object_key FROM object_deletions WHERE reason = 'upload_reconcile'")
        .await;
    let expected = ObjectKey::for_organization(
        world.fixture.org.as_uuid(),
        "screening",
        &format!("{}/{}.ogg", world.session, world.job(0).trigger_message_id),
    )
    .unwrap();
    assert_eq!(key, expected.as_str());
    delete_due(&world, backend.store(), Timestamp::now()).await;
    assert!(backend.stored_for(&expected).await.is_empty());
    assert!(matches!(
        backend.store().head(&expected).await,
        Err(StorageError::NotFound)
    ));
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM object_deletions WHERE reason = 'upload_reconcile' AND due_at <= clock_timestamp()")
            .await,
        0
    );
}

#[tokio::test]
async fn a_lost_upload_survives_stop_until_both_cleanup_deadlines_pass() {
    for backend in audio_backends() {
        let world = World::in_loop().await;
        world.voice(4).await;
        let message = world.job(0).trigger_message_id;
        let object = ObjectKey::for_organization(
            world.fixture.org.as_uuid(),
            "screening",
            &format!("{}/{}.ogg", world.session, message),
        )
        .unwrap();
        let store = GatedStore {
            world: &world,
            store: backend.store(),
            interruption: Interruption::LostAfterPut,
        };
        let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(world.channel.clone())];
        let settings = ats_core::messaging::audio::Settings {
            store: Some(&store),
            channels: &channels,
            gateway: None,
            upload: Default::default(),
        };
        assert!(
            ats_core::messaging::turns::handle_audio(
                &world.fixture.pool,
                &world.services(),
                LOCK,
                world.job(0),
                &settings
            )
            .await
            .is_err()
        );
        let bytes = backend.store().get(&object).await.unwrap().bytes;
        world.reply("stop", "STOP", None).await;
        let now = Timestamp::now();
        let mut tx = tenant_tx(&world.fixture.pool, world.fixture.org).await;
        let pending = ats_core::messaging::audio::playback(
            &mut tx,
            world.fixture.unit,
            world.session,
            message,
        )
        .await
        .unwrap();
        assert!(pending.is_none());
        tx.commit().await.unwrap();
        assert_eq!(
            world
                .fixture
                .count(
                    "SELECT count(*) FROM messaging_messages WHERE media_upload_state = 'pending'"
                )
                .await,
            1
        );
        let before = now.checked_add(SignedDuration::from_mins(10)).unwrap();
        let after = now.checked_add(SignedDuration::from_mins(31)).unwrap();
        for (time, expected) in [(before, 0), (after, 2), (after, 2)] {
            ats_core::messaging::turns::sweep_audio(
                &world.fixture.pool,
                LOCK,
                world.fixture.org,
                time,
                Default::default(),
            )
            .await
            .unwrap();
            assert_eq!(
                world
                    .fixture
                    .count(
                        "SELECT count(*) FROM object_deletions WHERE reason = 'upload_reconcile'"
                    )
                    .await,
                expected
            );
        }
        assert_eq!(
            world
                .fixture
                .count("SELECT count(*) FROM messaging_messages WHERE media_object_key IS NOT NULL")
                .await,
            0
        );
        let second = after.checked_add(SignedDuration::from_mins(30)).unwrap();
        let due = Timestamp::from_microsecond(world.fixture.count("SELECT (extract(epoch FROM max(due_at)) * 1000000)::bigint FROM object_deletions").await).unwrap();
        assert_eq!(due.as_microsecond(), second.as_microsecond());
        delete_due(&world, backend.store(), after).await;
        assert_deleted(&backend, &object).await;
        backend
            .store()
            .put(&object, &bytes, ContentKind::Ogg)
            .await
            .unwrap();
        delete_due(
            &world,
            backend.store(),
            second.checked_sub(SignedDuration::from_micros(1)).unwrap(),
        )
        .await;
        assert!(backend.store().head(&object).await.is_ok());
        delete_due(&world, backend.store(), second).await;
        assert_deleted(&backend, &object).await;
    }
}

fn audio_backends() -> [storage_support::Backend; 2] {
    [
        storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES),
        storage_support::Backend::s3(DEFAULT_MAX_OBJECT_BYTES),
    ]
}

async fn assert_deleted(backend: &storage_support::Backend, key: &ObjectKey) {
    assert!(matches!(
        backend.store().head(key).await,
        Err(StorageError::NotFound)
    ));
    assert!(backend.stored_for(key).await.is_empty());
}

async fn delete_due(world: &World, store: &dyn ObjectStore, at: Timestamp) {
    use ats_core::privacy::jobs::{DeleteDueObjects, delete_due_objects};
    use ats_core::repo::object_deletions::DueClock;
    delete_due_objects(
        &world.fixture.pool,
        Some(store),
        &DueClock::Injected(Arc::new(ats_core::ai::ManualClock::new(at))),
        DeleteDueObjects {
            organization_id: world.fixture.org.as_uuid(),
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_stale_upload_cannot_disarm_cleanup_for_its_replacement() {
    for first in [0, 1] {
        let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
        overlap_uploads(&backend, first, None).await;
    }
}

#[tokio::test]
async fn confirmed_replacement_keeps_cleanup_for_a_lost_older_write() {
    for backend in audio_backends() {
        for erase_first in [false, true] {
            overlap_uploads(&backend, 1, Some(erase_first)).await;
        }
    }
}

async fn overlap_uploads(
    backend: &storage_support::Backend,
    first: usize,
    confirmed: Option<bool>,
) {
    use tokio::sync::Notify;
    let world = World::in_loop().await;
    world.voice(4).await;
    let key = ObjectKey::for_organization(
        world.fixture.org.as_uuid(),
        "screening",
        &format!("{}/{}.ogg", world.session, world.job(0).trigger_message_id),
    )
    .unwrap();
    let started = [Arc::new(Notify::new()), Arc::new(Notify::new())];
    let release = [Arc::new(Notify::new()), Arc::new(Notify::new())];
    let done = [Notify::new(), Notify::new()];
    let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(world.channel.clone())];
    let run = |index: usize| {
        let (world, backend, started, release, channels, done) =
            (&world, backend, &started, &release, &channels, &done);
        async move {
            let store = GatedStore {
                world,
                store: backend.store(),
                interruption: Interruption::Gate {
                    lose_after_put: index == 0 && confirmed.is_some(),
                    started: started[index].clone(),
                    release: release[index].clone(),
                },
            };
            let settings = ats_core::messaging::audio::Settings {
                store: Some(&store),
                channels,
                gateway: None,
                upload: ats_core::messaging::audio::UploadSettings::from_lookup(
                    &|name| match name {
                        "SCREENING_UPLOAD_RECONCILE_MINUTES" if confirmed.is_some() => {
                            Some("1".to_owned())
                        }
                        "SCREENING_UPLOAD_REQUEST_SECONDS" if confirmed.is_some() && index == 1 => {
                            Some("60".to_owned())
                        }
                        _ => None,
                    },
                )
                .unwrap(),
            };
            let result = ats_core::messaging::turns::handle_audio(
                &world.fixture.pool,
                &world.services(),
                LOCK,
                world.job(0),
                &settings,
            )
            .await;
            if index == 0 && confirmed.is_some() {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap(), confirmed.is_some());
            }
            done[index].notify_one();
        }
    };
    let retry = Notify::new();
    let drive = async {
        started[0].notified().await;
        let first_deadline = Timestamp::from_microsecond(
            world
                .fixture
                .count(
                    "SELECT (extract(epoch FROM media_upload_start_by) * 1000000)::bigint
             FROM messaging_messages WHERE media_upload_state = 'pending'",
                )
                .await,
        )
        .unwrap();
        world.fixture.run("UPDATE messaging_sessions SET turn_claimed_until = clock_timestamp() - interval '1 second'").await;
        retry.notify_one();
        started[1].notified().await;
        if let Some(erase_first) = confirmed {
            release[first].notify_one();
            done[first].notified().await;
            let mut tx = tenant_tx(&world.fixture.pool, world.fixture.org).await;
            let playback = ats_core::messaging::audio::playback(
                &mut tx,
                world.fixture.unit,
                world.session,
                world.job(0).trigger_message_id,
            )
            .await
            .unwrap()
            .unwrap();
            tx.commit().await.unwrap();
            assert!(
                !playback
                    .read(backend.store(), world.fixture.org)
                    .await
                    .unwrap()
                    .is_empty()
            );
            if erase_first {
                erase(&world).await;
            } else {
                world.reply("stop", "STOP", None).await;
                let f = &world.fixture;
                assert_eq!(f.count("SELECT count(*) FROM privacy_requests").await, 0);
                let mut tx = f.begin().await;
                let disposed: bool = sqlx::query_scalar(
                    "SELECT EXISTS (
                        SELECT 1 FROM messaging_messages m
                        JOIN object_deletions d ON d.organization_id = m.organization_id
                        WHERE m.organization_id = $1 AND m.id = $2
                          AND m.media_object_key IS NULL AND m.media_upload_state IS NULL
                          AND d.object_key = $3 AND d.reason = 'disposed'
                          AND d.erasure_request_id IS NULL AND d.due_at <= clock_timestamp()
                    )",
                )
                .bind(f.org.as_uuid())
                .bind(world.job(0).trigger_message_id)
                .bind(key.as_str())
                .fetch_one(&mut *tx)
                .await
                .unwrap();
                assert!(disposed);
                tx.commit().await.unwrap();
            }
        } else {
            world.reply("stop", "STOP", None).await;
            release[first].notify_one();
            done[first].notified().await;
        }
        delete_due(&world, backend.store(), Timestamp::now()).await;
        if first == 0 {
            // The replacement still owns the pending key until its put settles.
            assert!(backend.store().head(&key).await.is_ok());
        } else {
            assert_deleted(backend, &key).await;
        }
        release[1 - first].notify_one();
        done[1 - first].notified().await;
        if confirmed.is_some() {
            assert!(backend.store().head(&key).await.is_ok());
            let due = Timestamp::from_microsecond(
                world
                    .fixture
                    .count(
                        "SELECT coalesce((extract(epoch FROM max(due_at)) * 1000000)::bigint, 0)
                 FROM object_deletions WHERE reason = 'upload_reconcile'",
                    )
                    .await,
            )
            .unwrap();
            assert!(
                due >= first_deadline
                    .checked_add(SignedDuration::from_secs(120))
                    .unwrap()
            );
            delete_due(
                &world,
                backend.store(),
                due.checked_sub(SignedDuration::from_micros(1)).unwrap(),
            )
            .await;
            assert!(backend.store().head(&key).await.is_ok());
            delete_due(&world, backend.store(), due).await;
            assert_deleted(backend, &key).await;
            return;
        }
        let future = Timestamp::now()
            .checked_add(SignedDuration::from_mins(31))
            .unwrap();
        delete_due(&world, backend.store(), future).await;
        assert!(backend.stored().await.is_empty());
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(
            run(0),
            async {
                retry.notified().await;
                run(1).await
            },
            drive
        );
    })
    .await
    .unwrap();
}

async fn correct_phone(world: &World, phone: &str) {
    use ats_core::candidates::{CandidateDraft, ValidationContext, validate};
    let f = &world.fixture;
    let candidate = CandidateId::from_uuid(f.uuid("SELECT id FROM candidates").await);
    let keys = ats_core::testing::digest_keys();
    let valid = validate(
        CandidateDraft {
            full_name: "Candidate".to_owned(),
            email: Some("a@example.test".to_owned()),
            phone: Some(phone.to_owned()),
            phone_country_code: None,
            tax_id: None,
            linkedin_url: None,
            country_code: None,
            postal_code: None,
            locale: None,
        },
        &ValidationContext {
            organization: f.org,
            unit_country: ats_core::country_packs::CountryCode::parse("US").unwrap(),
            keys: &keys,
        },
    )
    .unwrap();
    let at = Timestamp::now();
    let mut tx = tenant_tx(&f.pool, f.org).await;
    ats_core::repo::candidates::update(&mut tx, &keys, f.unit, candidate, &valid, at, at)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn check_exports(world: &World, hidden: bool) {
    use ats_core::privacy::{ExportAudience, audit::Actor, export, registry};
    use ats_core::testing;
    let f = &world.fixture;
    let at = Timestamp::now();
    let clock = ats_core::ai::ManualClock::new(at);
    let candidate = CandidateId::from_uuid(f.uuid("SELECT id FROM candidates").await);
    let user = testing::insert_user(
        &f.pool,
        f.org,
        &format!("{}@example.test", Uuid::new_v4()),
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    let token = testing::insert_session(&f.pool, f.org, user, at).await;
    let staff = ats_core::auth::sessions::resolve(&f.pool, &token, at)
        .await
        .unwrap()
        .unwrap()
        .1
        .unwrap();
    let (_, token) = testing::insert_portal_session(
        &f.pool,
        f.org,
        f.unit,
        candidate,
        "screening@example.test",
        at,
    )
    .await;
    let principal =
        ats_core::portal::sessions::authenticate(&f.pool, &testing::digest_keys(), &token, &clock)
            .await
            .unwrap()
            .unwrap();
    for (audience, actor) in [
        (ExportAudience::Staff(staff), Actor::User(user)),
        (
            ExportAudience::Candidate(principal),
            Actor::Candidate(candidate),
        ),
    ] {
        let mut tx = match &audience {
            ExportAudience::Staff(_) => tenant_tx(&f.pool, f.org).await,
            ExportAudience::Candidate(principal) => principal
                .begin(&f.pool, ats_core::portal::PortalAccess::Write, &clock)
                .await
                .unwrap()
                .unwrap(),
        };
        let doc = testing::export_document(
            &mut tx,
            &CandidateRef {
                business_unit_id: f.unit,
                candidate_id: candidate,
                at,
            },
            &export::Caller {
                audience: &audience,
                actor,
                trace_id: None,
            },
            export::ExportFor::NewRequest,
            &registry::ExportContext {
                keys: &testing::digest_keys(),
                store: None,
                clock: &clock,
                white_label_rpo: false,
                share_grant: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let row = &doc["ai_evaluations"][0];
        assert_eq!(row["feature"], "screening.transcription");
        if hidden {
            assert!(row.get("outcome").is_none());
            assert_eq!(row["recipient_unverified"], true);
        } else {
            assert_eq!(row["outcome"]["session_id"], world.session.to_string());
            assert_eq!(
                row["outcome"]["message_id"],
                world.job(0).trigger_message_id.to_string()
            );
        }
        assert!(!row.to_string().contains("private-canary"));
        assert!(!doc.to_string().contains("LanguageCanary"));
        assert!(!doc.to_string().contains("ModelCanary"));
    }
}

#[tokio::test]
async fn both_exports_hide_transcription_until_staff_confirm_the_recipient() {
    let world = World::in_loop().await;
    world
        .consent(ats_core::privacy::consents::ConsentAction::Granted)
        .await;
    world.voice(4).await;
    let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
    let case = &common::CASES[0];
    let provider = common::Harness::with_clock(
        case,
        vec![common::Fixture::load(case, "transcription_success")],
        Default::default(),
        ats_core::ai::ManualClock::new(common::start()).holding_every_sleep(),
    )
    .await;
    let gateway = provider
        .gateway
        .with_authorization_pool(world.fixture.pool.clone());
    let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(world.channel.clone())];
    let audio = ats_core::messaging::audio::Settings {
        store: Some(backend.store()),
        channels: &channels,
        gateway: Some(&gateway),
        upload: Default::default(),
    };
    assert!(
        ats_core::messaging::turns::handle_audio(
            &world.fixture.pool,
            &world.services(),
            LOCK,
            world.job(0),
            &audio
        )
        .await
        .unwrap()
    );
    assert_eq!(provider.mock.requests().len(), 1);
    assert_eq!(
        world
            .fixture
            .text("SELECT model FROM ai_scoring_audit_logs")
            .await,
        "whisper-1"
    );
    check_exports(&world, false).await;
    correct_phone(&world, "+15551239999").await;
    check_exports(&world, true).await;
    correct_phone(&world, PHONE).await;
    check_exports(&world, true).await;
    let f = &world.fixture;
    let mut tx = tenant_tx(&f.pool, f.org).await;
    ats_core::messaging::operations::confirm_recipient(
        &mut tx,
        f.unit,
        world.session,
        ats_core::privacy::audit::Actor::User(f.user),
        None,
        Timestamp::now(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    check_exports(&world, false).await;
}

#[tokio::test]
async fn failed_media_fetch_advances_the_turn() {
    let world = World::in_loop().await;
    world
        .send(
            "voice",
            Content::Audio(Secret::new("missing".to_owned())),
            None,
        )
        .await;
    let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
    let fake = Arc::new(ats_core::ai::FakeProvider::new());
    assert!(world.run_voice(backend.store(), &fake).await);
    assert_eq!(world.state().await, "in_question_loop 1");
    assert!(fake.transcribe_requests().is_empty());
    assert!(backend.stored().await.is_empty());
    assert_eq!(world.fixture.count("SELECT count(*) FROM messaging_messages WHERE transcript_status = 'failed' AND media_ref IS NULL").await, 1);
}

#[tokio::test]
async fn an_unsent_refusal_leaves_the_audio_retryable() {
    let world = World::in_loop().await;
    world
        .consent(ats_core::privacy::consents::ConsentAction::Granted)
        .await;
    world.voice(4).await;
    let f = &world.fixture;
    let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
    let store = GatedStore {
        world: &world,
        store: backend.store(),
        interruption: Interruption::CompetingPlan,
    };
    let fake = Arc::new(ats_core::ai::FakeProvider::new());
    assert!(!world.run_voice(&store, &fake).await);
    assert!(fake.transcribe_requests().is_empty());
    assert_eq!(f.text("SELECT transcript_status FROM messaging_messages WHERE content_kind = 'audio' AND transcription_deadline IS NULL").await, "pending");
    assert_eq!(
        f.count("SELECT count(*) FROM ai_scoring_audit_logs").await,
        0
    );
    assert!(world.run_voice(backend.store(), &fake).await);
    assert_eq!(fake.transcribe_requests().len(), 1);
    assert_eq!(f.text("SELECT transcript FROM messaging_messages WHERE content_kind = 'audio' AND transcript_status = 'done'").await, "private-canary");
    assert_eq!(
        f.count("SELECT count(*) FROM ai_scoring_audit_logs").await,
        1
    );
}

#[tokio::test]
async fn cancellation_and_correction_before_dispatch_prevent_the_call() {
    for correct in [false, true] {
        let world = World::in_loop().await;
        world
            .consent(ats_core::privacy::consents::ConsentAction::Granted)
            .await;
        world.voice(4).await;
        let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
        let store = GatedStore {
            world: &world,
            store: backend.store(),
            interruption: Interruption::BeforeDispatch(correct),
        };
        let fake = Arc::new(ats_core::ai::FakeProvider::new());
        assert!(!world.run_voice(&store, &fake).await);
        assert!(fake.transcribe_requests().is_empty());
        assert_eq!(
            world
                .fixture
                .count("SELECT count(*) FROM ai_scoring_audit_logs")
                .await,
            0
        );
    }
}

#[tokio::test]
async fn a_late_transcription_has_only_a_discard_audit() {
    use ats_core::ai::{FakeProvider, TranscribeStep};
    use ats_core::privacy::consents::ConsentAction;
    use tokio::sync::Notify;
    enum Change {
        Withdraw,
        Stop,
        Correct,
        Expire,
    }
    for change in [
        Change::Withdraw,
        Change::Stop,
        Change::Correct,
        Change::Expire,
    ] {
        let world = World::in_loop().await;
        world.consent(ConsentAction::Granted).await;
        world.voice(4).await;
        let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
        let fake = Arc::new(FakeProvider::new());
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        fake.script_transcription(TranscribeStep::Gated {
            started: started.clone(),
            release: release.clone(),
        });
        let interrupt = async {
            started.notified().await;
            match change {
                Change::Withdraw => world.consent(ConsentAction::Withdrawn).await,
                Change::Stop => world.reply("stop", "STOP", None).await,
                Change::Correct => correct_phone(&world, "+15551239999").await,
                Change::Expire => {
                    world.fixture.run("UPDATE messaging_messages SET transcription_deadline = clock_timestamp() - interval '1 second' WHERE transcription_deadline IS NOT NULL").await;
                    ats_core::messaging::turns::sweep_audio(
                        &world.fixture.pool,
                        LOCK,
                        world.fixture.org,
                        Timestamp::now(),
                        Default::default(),
                    )
                    .await
                    .unwrap();
                }
            }
            release.notify_one();
        };
        tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(world.run_voice(backend.store(), &fake), interrupt)
        })
        .await
        .unwrap();
        assert!(!world.run_voice(backend.store(), &fake).await);
        assert_eq!(fake.transcribe_requests().len(), 1);
        let f = &world.fixture;
        assert_eq!(
            f.count("SELECT count(*) FROM messaging_messages WHERE transcript IS NOT NULL")
                .await,
            0
        );
        assert_eq!(
            f.count("SELECT count(*) FROM ai_scoring_audit_logs").await,
            0
        );
        let expected = match change {
            Change::Withdraw => "ai.discarded_consent_changed",
            Change::Stop | Change::Correct | Change::Expire => "ai.discarded_superseded",
        };
        assert_eq!(
            f.count(&format!(
                "SELECT count(*) FROM audit_logs WHERE action = '{expected}'"
            ))
            .await,
            1
        );
        assert_eq!(
            f.count("SELECT count(*) FROM audit_logs WHERE action LIKE 'ai.discarded_%'")
                .await,
            1
        );
    }
}

#[tokio::test]
async fn a_missed_upload_deadline_never_starts_a_put() {
    let world = World::in_loop().await;
    world.voice(4).await;
    // Move the committed intent's start deadline back in this isolated database.
    sqlx::raw_sql(
        "CREATE FUNCTION expire_intent() RETURNS trigger LANGUAGE plpgsql AS $$
    BEGIN NEW.media_upload_start_by := clock_timestamp() - interval '1 second'; RETURN NEW; END $$;
    CREATE TRIGGER expire_intent BEFORE UPDATE OF media_upload_start_by ON messaging_messages
    FOR EACH ROW WHEN (NEW.media_upload_state = 'pending') EXECUTE FUNCTION expire_intent()",
    )
    .execute(&world.fixture.pool)
    .await
    .unwrap();
    let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
    let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(world.channel.clone())];
    let settings = ats_core::messaging::audio::Settings {
        store: Some(backend.store()),
        channels: &channels,
        gateway: None,
        upload: Default::default(),
    };
    let result = ats_core::messaging::turns::handle_audio(
        &world.fixture.pool,
        &world.services(),
        LOCK,
        world.job(0),
        &settings,
    )
    .await;
    assert!(result.is_err());
    assert!(backend.stored().await.is_empty());
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM messaging_messages WHERE media_upload_state = 'pending'")
            .await,
        1
    );
}

#[tokio::test]
async fn stop_and_erasure_physically_remove_confirmed_audio() {
    for backend in audio_backends() {
        for erase_first in [false, true] {
            let world = World::in_loop().await;
            world.voice(4).await;
            let key = ObjectKey::for_organization(
                world.fixture.org.as_uuid(),
                "screening",
                &format!("{}/{}.ogg", world.session, world.job(0).trigger_message_id),
            )
            .unwrap();
            let fake = Arc::new(ats_core::ai::FakeProvider::new());
            assert!(world.run_voice(backend.store(), &fake).await);
            assert!(backend.store().head(&key).await.is_ok());
            if erase_first {
                erase(&world).await;
            } else {
                world.reply("stop", "STOP", None).await;
            }
            delete_due(&world, backend.store(), Timestamp::now()).await;
            assert_deleted(&backend, &key).await;
        }
    }
}

#[tokio::test]
async fn erasure_before_upload_leaves_no_object_or_intent() {
    let world = World::in_loop().await;
    world.voice(4).await;
    erase(&world).await;
    let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
    let fake = Arc::new(ats_core::ai::FakeProvider::new());
    assert!(!world.run_voice(backend.store(), &fake).await);
    assert!(backend.stored().await.is_empty());
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM messaging_messages WHERE media_object_key IS NOT NULL")
            .await,
        0
    );
}

#[tokio::test]
async fn scoring_asks_one_probe_then_scores_both_parts_and_withdraws_audio_evidence() {
    use ats_core::privacy::consents::ConsentAction;
    let world = Arc::new(World::with_choice(Digit::One).await);
    underway::run_migrations(&world.fixture.pool).await.unwrap();
    sqlx::raw_sql("CREATE FUNCTION public.test_task_done() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
          PERFORM pg_notify('talvoro_test_task_done', NEW.task_queue_name || ':' || NEW.state::text);
          RETURN NEW;
        END $$;
        CREATE TRIGGER test_task_done AFTER UPDATE OF state ON underway.task
          FOR EACH ROW WHEN (NEW.state IN ('succeeded', 'failed', 'cancelled'))
          EXECUTE FUNCTION public.test_task_done();").execute(&world.fixture.pool).await.unwrap();
    let fixture = &world.fixture;
    let backend = Arc::new(storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES));
    let fake = Arc::new(ats_core::ai::FakeProvider::new());
    assert_eq!(
        fixture
            .text("SELECT ai_review FROM messaging_sessions")
            .await,
        "granted"
    );
    let criterion = fixture
        .uuid("SELECT (questions_snapshot->0->'criteria'->0->>'id')::uuid FROM messaging_sessions")
        .await;
    fake.respond_for("screening.score", serde_json::json!({"vague": true, "criteria": [{
        "criterion_id":criterion, "met":true, "evidence":[{"part":"m1","quote":"private-canary"}]
    }]}));
    world.voice(3).await;
    world.queued_turn(0, &backend, &fake).await;
    world.queued_delivery().await;
    assert_eq!(world.sent("follow_up").await, 1);
    assert_eq!(
        fixture
            .count("SELECT count(*) FROM screening_answer_scores")
            .await,
        0
    );
    fake.respond_for("screening.score", serde_json::json!({"vague": false, "criteria": [{
        "criterion_id":criterion, "met":true, "evidence":[{"part":"m1","quote":"private-canary"}]
    }]}));
    world.reply("probe", "An example", None).await;
    world.queued_turn(1, &backend, &fake).await;
    world.queued_delivery().await;
    assert_eq!(world.sent("follow_up").await, 1);
    assert_eq!(fake.requests().len(), 2);
    assert!(fake.requests()[1].content.contains("An example"));
    assert!(fake.requests()[1].content.contains("private-canary"));
    assert_eq!(
        fixture
            .count("SELECT count(*) FROM screening_answer_scores WHERE score = 100 AND vague")
            .await,
        1
    );
    assert_eq!(
        fixture
            .count("SELECT count(*) FROM ai_scoring_audit_logs WHERE feature = 'screening.score'")
            .await,
        2
    );
    assert_eq!(fixture.count("SELECT count(*) FROM messaging_messages WHERE direction = 'outbound' AND body LIKE '%private-canary%'").await, 0);
    for (ids, lengths) in [
        (vec![world.job(0).trigger_message_id], vec![14]),
        (
            vec![
                world.job(0).trigger_message_id,
                world.job(1).trigger_message_id,
            ],
            vec![14, 10],
        ),
    ] {
        assert_eq!(fixture.count(&format!("SELECT count(*) FROM ai_audit_payloads WHERE outcome::jsonb->'message_ids' = '{}'::jsonb AND outcome::jsonb->'part_lengths' = '{}'::jsonb AND to_jsonb(ai_audit_payloads)::text NOT LIKE '%private-canary%' AND to_jsonb(ai_audit_payloads)::text NOT LIKE '%An example%'", serde_json::json!(ids), serde_json::json!(lengths))).await, 1);
    }
    fake.respond_for(
        "screening.score",
        serde_json::json!({"vague":false, "criteria":[{
            "criterion_id":criterion, "met":true, "evidence":[{"part":"m1","quote":"Team"}]
        }]}),
    );
    world.reply("last", "Team work", None).await;
    world.queued_turn(2, &backend, &fake).await;
    world.queued_delivery().await;
    assert_eq!(world.state().await, "completed");
    assert_eq!(world.sent("closing").await, 1);
    assert_eq!(fixture.count("SELECT count(*) FROM messaging_messages WHERE delivery_status IN ('pending', 'sending')").await, 0);
    assert_eq!(
        fixture
            .count("SELECT count(*) FROM messaging_sessions WHERE turn_claim_token IS NOT NULL")
            .await,
        0
    );
    assert_eq!(world.sweep(Timestamp::now()).await.turns, 0);
    assert!(
        ats_core::privacy::ai_audit::verify(&mut tenant_tx(&fixture.pool, fixture.org).await)
            .await
            .unwrap()
            .verified
    );
    let original_audit = fixture
        .uuid("SELECT ai_audit_log_id FROM screening_answer_scores WHERE vague")
        .await;
    world.consent(ConsentAction::Withdrawn).await;
    assert_eq!(
        fixture
            .uuid("SELECT ai_audit_log_id FROM screening_answer_scores WHERE vague")
            .await,
        original_audit
    );
    assert_eq!(
        fixture
            .count("SELECT count(*) FROM screening_answer_scores WHERE score = 100")
            .await,
        1
    );
    assert_eq!(fixture.count("SELECT count(*) FROM screening_answer_scores WHERE reason = 'transcript_withdrawn' AND score IS NULL AND criteria_results IS NULL AND vague AND ai_audit_log_id IS NOT NULL").await, 1);
}

#[tokio::test]
async fn scoring_repairs_a_missing_criterion_once() {
    let world = World::with_choice(Digit::One).await;
    let fake = Arc::new(ats_core::ai::FakeProvider::new());
    let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
    let criterion = world
        .fixture
        .uuid("SELECT (questions_snapshot->0->'criteria'->0->>'id')::uuid FROM messaging_sessions")
        .await;
    fake.script(ats_core::ai::FakeStep::Respond(
        serde_json::json!({"vague":true,"criteria":[]}).to_string(),
    ));
    fake.respond_for(
        "screening.score",
        serde_json::json!({"vague":false,"criteria":[{
            "criterion_id":criterion,"met":false,"evidence":[]
        }]}),
    );
    world.reply("first", "One example", None).await;
    world.reply("second", "Another example", None).await;
    assert!(world.run_answer(1, backend.store(), &fake).await);
    assert_eq!(fake.requests().len(), 2);
    assert_eq!(world.sent("follow_up").await, 0);
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM screening_answer_scores WHERE score = 0 AND NOT vague")
            .await,
        1
    );
    let ids = serde_json::json!([
        world.job(0).trigger_message_id,
        world.job(1).trigger_message_id
    ]);
    assert_eq!(world.fixture.count(&format!("SELECT count(*) FROM ai_audit_payloads WHERE outcome::jsonb->'message_ids' = '{ids}'::jsonb AND outcome::jsonb->'part_lengths' = '[11,15]'::jsonb AND outcome NOT LIKE '%example%'")).await, 1);
}

#[tokio::test]
async fn scoring_resumes_the_probe_and_preserves_the_first_flag_on_failure() {
    for custom in [true, false] {
        let world = World::with_choice(Digit::One).await;
        let f = &world.fixture;
        if custom {
            f.run("UPDATE messaging_sessions SET questions_snapshot = jsonb_set(questions_snapshot, '{0,follow_up}', to_jsonb('Which project?'::text))").await;
        } else {
            f.run("UPDATE messaging_sessions SET questions_snapshot = jsonb_set(questions_snapshot, '{0,follow_up}', 'null')").await;
        }
        let criterion = f.uuid("SELECT (questions_snapshot->0->'criteria'->0->>'id')::uuid FROM messaging_sessions").await;
        let fake = Arc::new(ats_core::ai::FakeProvider::new());
        let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
        fake.respond_for("screening.score", serde_json::json!({"vague":true,"criteria":[{"criterion_id":criterion,"met":false,"evidence":[]}]}));
        world.reply("first", "My project", None).await;
        f.run(
            "UPDATE messaging_sessions SET last_inbound_at = last_inbound_at - interval '25 hours'",
        )
        .await;
        assert!(world.run_voice(backend.store(), &fake).await);
        world.deliver_all().await;
        assert_eq!(world.sent("resume").await, 1);
        world.reply("resume", "Hello", None).await;
        assert!(world.run(world.job(1)).await);
        world.deliver_all().await;
        assert_eq!(f.count("SELECT count(*) FROM messaging_messages WHERE role = 'follow_up' AND delivery_status = 'sent'").await, 1);
        assert_eq!(world.sent("question").await, 1);
        let prompt = f.text("SELECT body FROM messaging_messages WHERE role = 'follow_up' AND delivery_status = 'sent' AND question_id = (SELECT (questions_snapshot->0->>'id')::uuid FROM messaging_sessions)").await;
        if custom {
            assert_eq!(prompt, "Which project?");
        }
        world.reply("probe", "A concrete reply", None).await;
        if custom {
            fake.respond_for("screening.score", serde_json::json!({"vague":false,"criteria":[{"criterion_id":criterion,"met":true,"evidence":[{"part":"m2","quote":"concrete"}]}]}));
        } else {
            fake.respond_for(
                "screening.score",
                serde_json::json!({"vague":false,"criteria":[]}),
            );
        }
        assert!(world.run_answer(2, backend.store(), &fake).await);
        assert_eq!(fake.requests().len(), if custom { 2 } else { 3 });
        assert!(fake.requests()[1].content.contains(&prompt));
        assert!(fake.requests()[1].content.contains("A concrete reply"));
        let expected = if custom {
            "score = 100 AND criteria_results::text LIKE '%message_id%'"
        } else {
            "reason = 'evaluation_failed' AND score IS NULL"
        };
        assert_eq!(
            f.count(&format!(
                "SELECT count(*) FROM screening_answer_scores WHERE vague AND {expected}"
            ))
            .await,
            1
        );
        assert_eq!(f.count("SELECT count(*) FROM ai_audit_payloads WHERE to_jsonb(ai_audit_payloads)::text LIKE '%message_ids%' AND to_jsonb(ai_audit_payloads)::text NOT LIKE '%My project%'").await, if custom { 2 } else { 1 });
    }
}

#[tokio::test]
async fn scoring_skips_a_cleared_transcript_even_after_regrant() {
    use ats_core::privacy::consents::ConsentAction;
    for regrant in [false, true] {
        let world = World::with_choice(Digit::One).await;
        let fake = Arc::new(ats_core::ai::FakeProvider::new());
        let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
        world.voice(3).await;
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        fake.script_transcription(ats_core::ai::TranscribeStep::Gated {
            started: started.clone(),
            release: release.clone(),
        });
        let (won, ()) = tokio::time::timeout(Duration::from_secs(15), async {
            tokio::join!(world.run_voice(backend.store(), &fake), async {
                started.notified().await;
                world.reply("more", "Another part", None).await;
                release.notify_one();
            })
        })
        .await
        .unwrap();
        assert!(!won);
        assert_eq!(
            world
                .fixture
                .text(
                    "SELECT transcript_status FROM messaging_messages WHERE content_kind = 'audio'"
                )
                .await,
            "done"
        );
        world.consent(ConsentAction::Withdrawn).await;
        if regrant {
            world.consent(ConsentAction::Granted).await;
        }
        assert!(world.run_answer(1, backend.store(), &fake).await);
        assert!(fake.requests().is_empty());
        assert_eq!(
            world
                .fixture
                .text("SELECT reason FROM screening_answer_scores")
                .await,
            "no_consent"
        );
        assert_eq!(world.fixture.count("SELECT count(*) FROM audit_logs WHERE action = 'ai.skipped_no_consent' AND details->>'feature' = 'screening.score'").await, 1);
    }
}

#[tokio::test]
async fn scoring_discards_a_superseded_call_and_only_the_winner_advances() {
    gated_scoring("supersede").await;
}

#[tokio::test]
async fn scoring_fences_duplicate_jobs_and_recovers_a_spent_attempt() {
    gated_scoring("duplicate").await;
    gated_scoring("expire").await;
}

#[tokio::test]
async fn scoring_keeps_the_provider_answer_past_a_lock_timeout() {
    let world = World::with_choice(Digit::One).await;
    let criterion = world
        .fixture
        .uuid("SELECT (questions_snapshot->0->'criteria'->0->>'id')::uuid FROM messaging_sessions")
        .await;
    let fake = Arc::new(ats_core::ai::FakeProvider::new());
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    fake.script(ats_core::ai::FakeStep::Gated {
        output: serde_json::json!({"vague":false,"criteria":[{
            "criterion_id":criterion, "met":true, "evidence":[{"part":"m1","quote":"example"}]
        }]})
        .to_string(),
        started: started.clone(),
        release: release.clone(),
    });
    world.reply("first", "An example", None).await;
    let gateway = ats_core::testing::ai_feature::fake_gateway(
        fake.clone(),
        Arc::new(ats_core::ai::SystemClock),
    )
    .with_authorization_pool(world.fixture.pool.clone());
    let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
    let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(world.channel.clone())];
    let settings = ats_core::messaging::audio::Settings {
        store: Some(backend.store()),
        channels: &channels,
        gateway: Some(&gateway),
        upload: Default::default(),
    };
    let services = world.services();
    let job = ats_core::messaging::turns::handle_audio(
        &world.fixture.pool,
        &services,
        Duration::from_millis(200),
        world.job(0),
        &settings,
    );
    let (won, ()) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(job, async {
            started.notified().await;
            let mut holder = world.fixture.begin().await;
            sqlx::query("SELECT id FROM candidates FOR UPDATE")
                .execute(&mut *holder)
                .await
                .unwrap();
            release.notify_one();
            // A second waiting transaction shows that the first one timed out.
            let mut waiters = std::collections::HashSet::new();
            while waiters.len() < 2 {
                let seen: Vec<String> = sqlx::query_scalar(
                    "SELECT xact_start::text FROM pg_stat_activity
                     WHERE datname = current_database() AND wait_event_type = 'Lock'",
                )
                .fetch_all(&world.fixture.pool)
                .await
                .unwrap();
                waiters.extend(seen);
            }
            holder.commit().await.unwrap();
        })
    })
    .await
    .unwrap();
    assert!(won.unwrap());
    assert_eq!(fake.requests().len(), 1);
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM screening_answer_scores WHERE score = 100")
            .await,
        1
    );
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM ai_scoring_audit_logs WHERE feature = 'screening.score'")
            .await,
        1
    );
    assert_eq!(world.sent("question").await, 2);
}

#[tokio::test]
async fn scoring_discards_on_either_withdrawal() {
    gated_scoring("recording").await;
    gated_scoring("scoring").await;
}

async fn gated_scoring(scenario: &str) {
    let world = World::with_choice(Digit::One).await;
    let criterion = world
        .fixture
        .uuid("SELECT (questions_snapshot->0->'criteria'->0->>'id')::uuid FROM messaging_sessions")
        .await;
    assert_eq!(
        world
            .fixture
            .text("SELECT ai_review FROM messaging_sessions")
            .await,
        "granted"
    );
    let fake = Arc::new(ats_core::ai::FakeProvider::new());
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let judgment = serde_json::json!({"vague": matches!(scenario, "recording" | "scoring"), "criteria": [{
        "criterion_id":criterion, "met":true, "evidence":[{"part":"m1","quote":"example"}]
    }]});
    fake.script(ats_core::ai::FakeStep::Gated {
        output: judgment.to_string(),
        started: started.clone(),
        release: release.clone(),
    });
    fake.respond_for("screening.score", judgment);
    let withdrawal = matches!(scenario, "recording" | "scoring");
    let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
    let channels: [Arc<dyn MessagingChannel>; 1] = [Arc::new(world.channel.clone())];
    if withdrawal {
        world.voice(3).await;
    } else {
        world.reply("first", "An example", None).await;
    }
    let gateway = ats_core::testing::ai_feature::fake_gateway(
        fake.clone(),
        Arc::new(ats_core::ai::SystemClock),
    )
    .with_authorization_pool(world.fixture.pool.clone());
    let settings = ats_core::messaging::audio::Settings {
        store: Some(backend.store()),
        channels: &channels,
        gateway: Some(&gateway),
        upload: Default::default(),
    };
    let services = world.services();
    let run = |job| {
        ats_core::messaging::turns::handle_audio(
            &world.fixture.pool,
            &services,
            LOCK,
            job,
            &settings,
        )
    };
    let (first, second) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(run(world.job(0)), async {
            started.notified().await;
            let result = match scenario {
                "supersede" => {
                    world.reply("second", "More details", None).await;
                    run(world.job(1)).await
                }
                "expire" => {
                    world.fixture.run("UPDATE messaging_sessions SET turn_claimed_until = clock_timestamp() - interval '1 second'").await;
                    run(world.job(0)).await
                }
                "duplicate" => run(world.job(0)).await,
                _ => {
                    let f = &world.fixture;
                    let purpose = if scenario == "recording" { ats_core::country_packs::Purpose::InterviewRecording } else { ats_core::country_packs::Purpose::AiScoring };
                    ats_core::testing::ai_feature::append_consent(&f.pool, f.org, f.unit,
                        CandidateId::from_uuid(f.uuid("SELECT candidate_id FROM messaging_sessions").await),
                        purpose, ats_core::privacy::consents::ConsentAction::Withdrawn, 1, None, Timestamp::now()).await;
                    Ok(false)
                }
            };
            release.notify_one();
            result
        })
    })
    .await
    .unwrap();
    if scenario != "supersede" {
        assert_eq!(fake.requests().len(), 1);
        assert_eq!(first.unwrap(), scenario != "expire");
        assert_eq!(second.unwrap(), scenario == "expire");
        if scenario != "duplicate" {
            let reason = if withdrawal {
                "no_consent"
            } else {
                "evaluation_failed"
            };
            assert_eq!(
                world
                    .fixture
                    .text("SELECT reason FROM screening_answer_scores WHERE score IS NULL")
                    .await,
                reason
            );
            assert_eq!(world.fixture.count("SELECT count(*) FROM ai_scoring_audit_logs WHERE feature = 'screening.score'").await, 0);
            assert_eq!(world.sent("follow_up").await, 0);
            let action = if withdrawal {
                "ai.discarded_consent_changed"
            } else {
                "ai.discarded_superseded"
            };
            assert_eq!(
                world
                    .fixture
                    .count(&format!(
                        "SELECT count(*) FROM audit_logs WHERE action = '{action}'"
                    ))
                    .await,
                1
            );
            if withdrawal {
                let purpose = if scenario == "recording" {
                    "interview_recording"
                } else {
                    "ai_scoring"
                };
                assert_eq!(world.fixture.count(&format!("SELECT count(*) FROM audit_logs WHERE action = '{action}' AND details->>'purpose' = '{purpose}'")).await, 1);
            }
        }
        return;
    }
    assert!(!first.unwrap());
    assert!(second.unwrap());
    assert_eq!(fake.requests().len(), 2);
    assert!(fake.requests()[1].content.contains("More details"));
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM screening_answer_scores WHERE score = 100")
            .await,
        1
    );
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM audit_logs WHERE action = 'ai.discarded_superseded'")
            .await,
        1
    );
    assert_eq!(
        world
            .fixture
            .count("SELECT count(*) FROM ai_scoring_audit_logs WHERE feature = 'screening.score'")
            .await,
        1
    );
}

fn labelled_scoring_inputs(
    request: &ats_core::ai::provider::ProviderRequest,
) -> Vec<serde_json::Value> {
    request
        .content
        .split("\n\n")
        .zip(["screening_rubric", "untrusted_candidate_data"])
        .map(|(part, label)| {
            let mut lines = part.lines();
            assert!(
                lines
                    .next()
                    .unwrap()
                    .contains(&format!("label=\"{label}\""))
            );
            serde_json::from_str(lines.next().unwrap()).unwrap()
        })
        .collect()
}

fn quote_last_part(request: &ats_core::ai::provider::ProviderRequest) -> serde_json::Value {
    let inputs = labelled_scoring_inputs(request);
    let part = inputs[1]["answer"].as_array().unwrap().last().unwrap();
    serde_json::json!({"vague":false,"criteria":[{
        "criterion_id":inputs[0]["criteria"][0]["id"],"met":true,
        "evidence":[{"part":part["part"],"quote":part["text"]}]
    }]})
}

async fn compare_channels(parts: Vec<String>) -> proptest::test_runner::TestCaseResult {
    use proptest::prelude::*;
    let mut outputs = Vec::new();
    for audio in [false, true] {
        let world = World::with_choice(Digit::One).await;
        let fixture = &world.fixture;
        let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
        let fake = Arc::new(ats_core::ai::FakeProvider::new());
        let criterion = Uuid::from_u128(1);
        fixture.run(&format!("UPDATE messaging_sessions SET questions_snapshot = jsonb_set(questions_snapshot, '{{0,criteria,0,id}}', to_jsonb('{criterion}'::text))")).await;
        for (index, part) in parts.iter().enumerate() {
            let id = format!("part-{index}");
            if audio {
                world.voice_part(&id, 3, part).await;
            } else {
                world.reply(&id, part, None).await;
            }
        }
        let quote = parts.last().unwrap();
        fake.respond_with("screening.score", quote_last_part);
        prop_assert!(
            world
                .run_answer(parts.len() - 1, backend.store(), &fake)
                .await
        );
        prop_assert_eq!(
            fake.transcribe_requests().len(),
            if audio { parts.len() } else { 0 }
        );
        let calls = fake.requests();
        prop_assert_eq!(calls.len(), 1);
        let request = &calls[0];
        prop_assert!(request.content.contains("screening_rubric"));
        prop_assert!(request.content.contains("untrusted_candidate_data"));
        let result = fixture.text("SELECT jsonb_build_object('score', score, 'vague', vague, 'quote', substring(coalesce(m.transcript, m.body) FROM (e->>'start')::int + 1 FOR (e->>'end')::int - (e->>'start')::int))::text FROM screening_answer_scores s CROSS JOIN LATERAL jsonb_array_elements(s.criteria_results->0->'evidence') e JOIN messaging_messages m ON m.id = (e->>'message_id')::uuid").await;
        let stored: serde_json::Value = serde_json::from_str(&result).unwrap();
        // The stored range keeps the characters cleaning removes inside it.
        let clean = |text: &str| sanitize(text, usize::MAX).text;
        prop_assert_eq!(&stored["score"], 100);
        prop_assert_eq!(&stored["vague"], false);
        let heard = |text: &str| clean(&text.replace('\r', ""));
        let quoted = heard(stored["quote"].as_str().unwrap());
        prop_assert_eq!(&quoted, &heard(quote.trim()));
        outputs.push((
            labelled_scoring_inputs(request),
            quote_last_part(request),
            quoted,
        ));
    }
    prop_assert_eq!(&outputs[0], &outputs[1]);
    Ok(())
}

#[test]
fn scoring_matches_across_whatsapp_text_and_transcribed_audio() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut runner = TestRunner::new(Config {
        cases: 6,
        failure_persistence: None,
        ..Config::default()
    });
    let compare = |parts| runtime.block_on(compare_channels(parts));
    compare(vec!["x".into()]).unwrap();
    compare(vec!["a".into(), "b".into(), "z".repeat(3998)]).unwrap();
    // Line breaks, combining marks, and joiners at both edges of the parts.
    compare(vec![
        "\ncafe\u{301}\r\n\u{1f469}\u{200d}\u{1f4bb}\r\n".into(),
        "\u{301}\u{645}\u{6cc}\u{200c}\u{631}\u{648}\u{645}\u{200d}".into(),
    ])
    .unwrap();
    let character = prop::sample::select(vec![
        'a',
        '\u{e9}',
        'e',
        '\u{301}',
        '\u{327}',
        '\u{200c}',
        '\u{200d}',
        '\u{200b}',
        '\u{1f30d}',
        '\u{6f22}',
        '\u{1100}',
        '\u{1161}',
        '<',
        '=',
        '\u{338}',
        '\n',
        '\r',
        ' ',
    ]);
    // Empty text after cleaning is no answer; the alphabet cannot spell NUL or a stop word.
    let part = prop::collection::vec(character, 1..=1333)
        .prop_map(|chars| chars.into_iter().collect::<String>())
        .prop_filter("empty after cleaning", |text| {
            !sanitize(text, usize::MAX).text.trim().is_empty()
        });
    runner
        .run(&prop::collection::vec(part, 1..=3), compare)
        .unwrap();
}

#[test]
fn scoring_never_sends_a_second_probe_or_model_text() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut runner = TestRunner::new(Config {
        cases: 8,
        failure_persistence: None,
        ..Config::default()
    });
    let check = |input| runtime.block_on(check_probe_bounds(input));
    check((true, false, 6, true, true)).unwrap();
    runner
        .run(
            &(
                any::<bool>(),
                any::<bool>(),
                1usize..=6,
                any::<bool>(),
                any::<bool>(),
            ),
            check,
        )
        .unwrap();
}

async fn check_probe_bounds(
    (first, second, count, interleave, audio): (bool, bool, usize, bool, bool),
) -> proptest::test_runner::TestCaseResult {
    use proptest::prelude::*;
    let world = World::with_choice(Digit::One).await;
    let fixture = &world.fixture;
    let criterion = fixture
        .uuid("SELECT (questions_snapshot->0->'criteria'->0->>'id')::uuid FROM messaging_sessions")
        .await;
    let fake = Arc::new(ats_core::ai::FakeProvider::new());
    let backend = storage_support::Backend::local(DEFAULT_MAX_OBJECT_BYTES);
    let mut messages = 0;
    for (round, vague) in [first, second].into_iter().enumerate() {
        fake.respond_for("screening.score", serde_json::json!({"vague":vague,"criteria":[{
                    "criterion_id":criterion, "met":true, "evidence":[{"part":"m1","quote":"model-only-canary"}]
                }]}));
        let start = messages;
        for index in 0..count {
            let id = format!("reply-{round}-{index}");
            if audio && index % 2 == 0 {
                world.voice_part(&id, 3, "Example").await;
            } else {
                world.reply(&id, "Example", None).await;
            }
            if index < 5 {
                messages += 1;
                if interleave && index > 0 {
                    prop_assert!(!world.run_answer(messages - 2, backend.store(), &fake).await);
                }
            }
        }
        prop_assert_eq!(world.turns.enqueued.lock().unwrap().len(), messages);
        for index in start..messages {
            let won = world.run_answer(index, backend.store(), &fake).await;
            prop_assert_eq!(won, index + 1 == messages);
        }
        prop_assert!(!world.run_answer(messages - 1, backend.store(), &fake).await);
        world.deliver_all().await;
        if !first {
            break;
        }
    }
    prop_assert_eq!(world.sent("follow_up").await, i64::from(first));
    prop_assert_eq!(fake.requests().len(), 1 + usize::from(first));
    prop_assert!(fake.requests().len() <= messages);
    let audio_count = fixture
        .count("SELECT count(*) FROM messaging_messages WHERE counted AND content_kind = 'audio'")
        .await;
    prop_assert_eq!(fake.transcribe_requests().len(), audio_count as usize);
    prop_assert_eq!(fixture.count("SELECT count(*) FROM messaging_messages WHERE counted AND role IN ('answer','follow_up_answer')").await, messages as i64);
    prop_assert_eq!(
        fixture
            .count("SELECT count(*) FROM screening_answer_scores WHERE score = 0")
            .await,
        1
    );
    prop_assert_eq!(fixture.count("SELECT count(*) FROM messaging_messages WHERE direction = 'outbound' AND body LIKE '%model-only-canary%'").await, 0);
    Ok(())
}

const QUEUE_IDLE: &str = "SELECT NOT EXISTS (
    SELECT 1 FROM underway.task AS task
    WHERE task.state IN ('pending', 'in_progress')
      AND task.input -> 'step_input' ->> 'organization_id' = ($1::uuid)::text
      AND (
          (task.task_queue_name = 'screening.turn'
           AND task.input -> 'step_input' ->> 'session_id' = ($2::uuid)::text)
          OR
          (task.task_queue_name = 'messaging.deliver'
           AND EXISTS (
               SELECT 1 FROM messaging_messages AS message
               WHERE message.organization_id = $1 AND message.session_id = $2
                 AND message.id::text = task.input -> 'step_input' ->> 'message_id'
           ))
      )
)";

impl World {
    async fn queue_idle(&self) -> bool {
        let mut tx = self.fixture.begin().await;
        sqlx::query_scalar(QUEUE_IDLE)
            .bind(self.fixture.org.as_uuid())
            .bind(self.session)
            .fetch_one(&mut *tx)
            .await
            .unwrap()
    }

    async fn finish_task(
        &self,
        worker: underway::job::JobHandle,
        name: &str,
        mut done: sqlx::postgres::PgListener,
    ) {
        let notification = tokio::time::timeout(Duration::from_secs(15), done.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(notification.payload(), format!("{name}:succeeded"));
        worker.shutdown().await.unwrap();
        assert!(self.queue_idle().await);
    }

    async fn listener(&self) -> sqlx::postgres::PgListener {
        let mut done = sqlx::postgres::PgListener::connect_with(&self.fixture.pool)
            .await
            .unwrap();
        done.listen("talvoro_test_task_done").await.unwrap();
        done
    }

    async fn queued_turn(
        self: &Arc<Self>,
        index: usize,
        backend: &Arc<storage_support::Backend>,
        fake: &Arc<ats_core::ai::FakeProvider>,
    ) {
        let world = self.clone();
        let backend = backend.clone();
        let fake = fake.clone();
        let job = underway::Job::builder()
            .step(move |_, input: ScreeningTurnInput| {
                let world = world.clone();
                let backend = backend.clone();
                let fake = fake.clone();
                async move {
                    let gateway = ats_core::testing::ai_feature::fake_gateway(
                        fake,
                        Arc::new(ats_core::ai::SystemClock),
                    )
                    .with_authorization_pool(world.fixture.pool.clone());
                    let channels: [Arc<dyn MessagingChannel>; 1] =
                        [Arc::new(world.channel.clone())];
                    let settings = ats_core::messaging::audio::Settings {
                        store: Some(backend.store()),
                        channels: &channels,
                        gateway: Some(&gateway),
                        upload: Default::default(),
                    };
                    assert!(
                        ats_core::messaging::turns::handle_audio(
                            &world.fixture.pool,
                            &world.services(),
                            LOCK,
                            input,
                            &settings
                        )
                        .await
                        .unwrap()
                    );
                    underway::To::done()
                }
            })
            .name("screening.turn")
            .pool(self.fixture.pool.clone())
            .build()
            .await
            .unwrap();
        let done = self.listener().await;
        job.enqueue(&self.job(index)).await.unwrap();
        assert!(!self.queue_idle().await);
        self.finish_task(job.start(), "screening.turn", done).await;
    }

    async fn queued_delivery(self: &Arc<Self>) {
        let world = self.clone();
        let job = underway::Job::builder()
            .step(move |_, input: ats_core::queue::MessageDeliveryInput| {
                let world = world.clone();
                async move {
                    let channels: [Arc<dyn MessagingChannel>; 1] =
                        [Arc::new(world.channel.clone())];
                    let settings = Settings {
                        session: world.services(),
                        channels: &channels,
                        secret_keys: Some(&world.fixture.secret_keys),
                        public_origin: "https://jobs.example.test",
                        reply_days: 7,
                        lock_timeout: LOCK,
                        monotonic: &Instant::now,
                    };
                    deliver(&world.fixture.pool, &settings, input)
                        .await
                        .unwrap();
                    underway::To::done()
                }
            })
            .name("messaging.deliver")
            .pool(self.fixture.pool.clone())
            .build()
            .await
            .unwrap();
        let done = self.listener().await;
        let input = *self.queue.enqueued.lock().unwrap().last().unwrap();
        job.enqueue(&input).await.unwrap();
        assert!(!self.queue_idle().await);
        self.finish_task(job.start(), "messaging.deliver", done)
            .await;
    }
}
