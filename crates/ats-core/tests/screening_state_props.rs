//! The session properties of async screening spec §6.1 against PostgreSQL: random sequences of
//! replies, deliveries, turns, window closures, sweeps, cancels, contact corrections and
//! confirmations drive the real loop, and the stored rows are checked after every event.

mod screening_support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ats_core::candidates::{CandidateDraft, ValidationContext, validate};
use ats_core::country_packs::CountryCode;
use ats_core::ids::{CandidateId, ChannelAccountId};
use ats_core::messaging::delivery::{Settings, deliver};
use ats_core::messaging::inbound::{Account, Content, InboundEvent, Received, Services, receive};
use ats_core::messaging::operations::{cancel, confirm_recipient};
use ats_core::messaging::session::{Digit, SessionEvent, SessionStatus, transition};
use ats_core::messaging::turns::{handle, sweep};
use ats_core::messaging::{ChannelKind, MessagingChannel, SendFailure};
use ats_core::privacy::audit::Actor;
use ats_core::repo;
use ats_core::secret::Secret;
use ats_core::testing::fake_channel::FakeChannel;
use ats_core::testing::{self, tenant_tx};
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use screening_support::{Fixture, PHONE, RecordingQueue, RecordingTurns};
use sqlx::Row;
use uuid::Uuid;

const LOCK: Duration = Duration::from_secs(5);
const OTHER_PHONE: &str = "+15551239999";
const EMAIL: &str = "a@example.test";

#[derive(Debug, Clone, Copy)]
enum Say {
    One,
    Two,
    Stop,
    Text,
}

#[derive(Debug, Clone)]
enum Event {
    Reply {
        say: Say,
        /// Carries the session's choice button (WhatsApp).
        button: bool,
        /// Replies to a message: an outbound one of the session by index, or an unknown one.
        context: Option<u8>,
        /// Written before the session started: a late or replayed delivery.
        stale: bool,
    },
    /// The provider delivers the previous inbound message again.
    Redeliver,
    Deliver,
    /// The next send fails.
    DeliverFailing,
    /// The provider has the pending prompt and the result of its send is not written.
    LeaveInFlight,
    RunTurns,
    CloseWindow,
    Sweep {
        days: i64,
    },
    Cancel,
    Correct {
        other: bool,
    },
    Confirm,
}

fn event() -> impl Strategy<Value = Event> {
    let say = prop_oneof![
        3 => Just(Say::One),
        3 => Just(Say::Two),
        1 => Just(Say::Stop),
        6 => Just(Say::Text),
    ];
    prop_oneof![
        24 => (say, any::<bool>(), prop::option::of(0_u8..6), prop::bool::weighted(0.1))
            .prop_map(|(say, button, context, stale)| Event::Reply { say, button, context, stale }),
        6 => Just(Event::LeaveInFlight),
        3 => Just(Event::Redeliver),
        24 => Just(Event::Deliver),
        3 => Just(Event::DeliverFailing),
        18 => Just(Event::RunTurns),
        3 => Just(Event::CloseWindow),
        1 => (0_i64..10).prop_map(|days| Event::Sweep { days }),
        1 => Just(Event::Cancel),
        2 => any::<bool>().prop_map(|other| Event::Correct { other }),
        1 => Just(Event::Confirm),
    ]
}

#[derive(Debug)]
struct Message {
    direction: String,
    role: String,
    question: Option<Uuid>,
    delivery: Option<String>,
}

#[derive(Debug)]
struct Snapshot {
    status: SessionStatus,
    end_reason: Option<String>,
    unverified: bool,
    messages: BTreeMap<Uuid, Message>,
}

struct World {
    fixture: Fixture,
    queue: RecordingQueue,
    turns: RecordingTurns,
    channel: FakeChannel,
    kind: ChannelKind,
    session: Uuid,
    last_reply: Option<(String, Say, bool, Option<String>, Timestamp)>,
    replies: u32,
    /// The stored replies: the ID, whether a button was pressed, and the digest of what it replies to.
    replied: Vec<(Uuid, bool, Option<String>)>,
}

impl World {
    async fn new(kind: ChannelKind, enrolled: bool) -> Self {
        let fixture = Fixture::new().await;
        if kind == ChannelKind::Whatsapp {
            fixture.whatsapp_account().await;
        } else {
            fixture.sms_account().await;
        }
        let application = fixture.application(EMAIL).await;
        fixture.questions(application).await;
        fixture
            .run(
                "UPDATE screening_question_sets SET questions = questions || jsonb_build_array(
                     jsonb_build_object('id', gen_random_uuid(), 'text', 'How?', 'criteria',
                         questions->0->'criteria'))",
            )
            .await;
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
            .expect("start");
        Self {
            fixture,
            queue,
            turns: RecordingTurns::default(),
            channel: FakeChannel::new(kind),
            kind,
            session: started.session,
            last_reply: None,
            replies: 0,
            replied: Vec::new(),
        }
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
            deliver(&self.fixture.pool, &settings, input)
                .await
                .expect("deliver");
        }
    }

    async fn receive(
        &mut self,
        id: &str,
        say: Say,
        button: bool,
        context: Option<&str>,
        at: Timestamp,
    ) {
        let account = Account {
            id: ChannelAccountId::from_uuid(
                self.fixture
                    .uuid("SELECT id FROM messaging_channel_accounts")
                    .await,
            ),
            channel: self.kind,
            verification_revision: 1,
        };
        let (text, digit) = match say {
            Say::One => ("1", Some(Digit::One)),
            Say::Two => ("2", Some(Digit::Two)),
            Say::Stop => ("STOP", None),
            Say::Text => ("Because I like it", None),
        };
        let button_payload = digit
            .filter(|_| button && self.kind == ChannelKind::Whatsapp)
            .map(|digit| self.fixture.page_key.choice_payload(self.session, digit));
        let pressed = button_payload.is_some();
        let context_hash = context.map(|context| {
            hex::encode(self.fixture.hash_key.message_id_digest(
                self.fixture.org,
                self.kind,
                account.id,
                context,
            ))
        });
        let mut tx = tenant_tx(&self.fixture.pool, self.fixture.org).await;
        let received = receive(
            &mut tx,
            &self.services(),
            account,
            InboundEvent {
                sender: Secret::new(PHONE.to_owned()),
                provider_message_id: Secret::new(id.to_owned()),
                received_at: at,
                precision: Duration::from_secs(1),
                content: Content::Text(Secret::new(text.to_owned())),
                context_id: context.map(|id| Secret::new(id.to_owned())),
                button_payload,
            },
            Timestamp::now(),
        )
        .await
        .expect("receive");
        tx.commit().await.expect("commit");
        if let Received::Stored(id) = received {
            self.replied.push((id, pressed, context_hash));
        }
    }

    /// The replies that are bound to an opening.
    async fn bound(&self) -> Vec<String> {
        let mut bound = Vec::new();
        for (id, pressed, context) in &self.replied {
            let answers_opening = match context {
                Some(hash) => {
                    self.fixture
                        .count(&format!(
                            "SELECT count(*) FROM messaging_messages
                             WHERE role = 'opening' AND provider_message_hash = '\\x{hash}'"
                        ))
                        .await
                        > 0
                }
                None => false,
            };
            if *pressed || answers_opening {
                bound.push(id.to_string());
            }
        }
        bound
    }

    async fn correct(&self, phone: &str) {
        let candidate =
            CandidateId::from_uuid(self.fixture.uuid("SELECT id FROM candidates").await);
        let keys = testing::digest_keys();
        let valid = validate(
            CandidateDraft {
                full_name: "Candidate".to_owned(),
                email: Some(EMAIL.to_owned()),
                phone: Some(phone.to_owned()),
                phone_country_code: None,
                tax_id: None,
                linkedin_url: None,
                country_code: None,
                postal_code: None,
                locale: None,
            },
            &ValidationContext {
                organization: self.fixture.org,
                unit_country: CountryCode::parse("US").unwrap(),
                keys: &keys,
            },
        )
        .expect("a valid candidate");
        let at = Timestamp::now();
        let mut tx = tenant_tx(&self.fixture.pool, self.fixture.org).await;
        repo::candidates::update(&mut tx, &keys, self.fixture.unit, candidate, &valid, at, at)
            .await
            .expect("update")
            .expect("the candidate");
        tx.commit().await.expect("commit");
    }

    async fn apply(&mut self, event: &Event) {
        match *event {
            Event::Reply {
                say,
                button,
                context,
                stale,
            } => {
                // The fake channel numbers the messages it takes.
                let context =
                    context.map(|nth| format!("fake-{}-{}", self.kind, u32::from(nth) + 1));
                self.replies += 1;
                let id = format!("in-{}", self.replies);
                let at = if stale {
                    Timestamp::now() - SignedDuration::from_hours(24 * 365 * 2)
                } else {
                    Timestamp::now()
                };
                self.receive(&id, say, button, context.as_deref(), at).await;
                self.last_reply = Some((id, say, button, context, at));
            }
            Event::Redeliver => {
                if let Some((id, say, button, context, at)) = self.last_reply.clone() {
                    self.receive(&id, say, button, context.as_deref(), at).await;
                }
            }
            Event::Deliver => self.deliver_all().await,
            Event::DeliverFailing => {
                self.channel.fail_next(1, SendFailure::Retryable);
                self.deliver_all().await;
            }
            Event::LeaveInFlight => {
                // As a delivery claims: a question waits for the acknowledgement's final result.
                self.fixture
                    .run(
                        "UPDATE messaging_messages m SET delivery_status = 'sending',
                             attempts = attempts + 1, claim_token = gen_random_uuid(),
                             claimed_until = now() - interval '1 second',
                             first_claimed_at = coalesce(first_claimed_at, clock_timestamp())
                         WHERE delivery_status = 'pending' AND attempts < 4
                             AND role IN ('opening', 'question', 'resume')
                             AND NOT (role = 'question' AND EXISTS (
                                 SELECT 1 FROM messaging_messages a
                                 WHERE a.session_id = m.session_id AND a.role = 'consent_ack'
                                     AND a.delivery_status IN ('pending', 'sending')))",
                    )
                    .await;
            }
            Event::RunTurns => {
                let jobs = self.turns.enqueued.lock().unwrap().clone();
                for job in jobs {
                    handle(&self.fixture.pool, &self.services(), LOCK, job)
                        .await
                        .expect("turn");
                }
            }
            Event::CloseWindow => {
                self.fixture
                    .run(
                        "UPDATE messaging_sessions
                         SET last_inbound_at = last_inbound_at - interval '25 hours'",
                    )
                    .await;
            }
            Event::Sweep { days } => {
                sweep(
                    &self.fixture.pool,
                    &self.services(),
                    LOCK,
                    self.fixture.org,
                    Timestamp::now() + SignedDuration::from_hours(24 * days),
                )
                .await
                .expect("sweep");
            }
            Event::Cancel => {
                let mut tx = tenant_tx(&self.fixture.pool, self.fixture.org).await;
                let actor = Actor::User(self.fixture.user);
                if cancel(
                    &mut tx,
                    self.fixture.unit,
                    self.session,
                    actor,
                    None,
                    Timestamp::now(),
                )
                .await
                .is_ok()
                {
                    tx.commit().await.expect("commit");
                }
            }
            Event::Correct { other } => {
                self.correct(if other { OTHER_PHONE } else { PHONE }).await;
            }
            Event::Confirm => {
                let mut tx = tenant_tx(&self.fixture.pool, self.fixture.org).await;
                let actor = Actor::User(self.fixture.user);
                if confirm_recipient(
                    &mut tx,
                    self.fixture.unit,
                    self.session,
                    actor,
                    None,
                    Timestamp::now(),
                )
                .await
                .is_ok()
                {
                    tx.commit().await.expect("commit");
                }
            }
        }
    }

    async fn snapshot(&self) -> Snapshot {
        let mut tx = self.fixture.begin().await;
        let session = sqlx::query(
            "SELECT status, end_reason, recipient_unverified_at IS NOT NULL AS unverified
             FROM messaging_sessions",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let messages = sqlx::query(
            "SELECT id, direction, role, question_id, delivery_status FROM messaging_messages",
        )
        .fetch_all(&mut *tx)
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.get("id"),
                Message {
                    direction: row.get("direction"),
                    role: row.get("role"),
                    question: row.get("question_id"),
                    delivery: row.get("delivery_status"),
                },
            )
        })
        .collect();
        Snapshot {
            status: SessionStatus::parse(session.get("status")).expect("a status"),
            end_reason: session.get("end_reason"),
            unverified: session.get("unverified"),
            messages,
        }
    }
}

/// The statuses the table of §6.1 reaches from `from`: one event of this test can settle held
/// messages and move a session more than once.
fn reachable(from: SessionStatus) -> Vec<SessionStatus> {
    let mut seen = vec![from];
    let mut next = 0;
    while next < seen.len() {
        for event in SessionEvent::ALL {
            if let Some((to, _)) = transition(seen[next], event)
                && !seen.contains(&to)
            {
                seen.push(to);
            }
        }
        next += 1;
    }
    seen
}

const PROMPTS: [&str; 4] = ["opening", "question", "follow_up", "resume"];

async fn check(world: &World, before: &Snapshot, after: &Snapshot, event: &Event) {
    let what = format!("after {event:?}: {before:?} -> {after:?}");
    assert!(reachable(before.status).contains(&after.status), "{what}");
    if !before.status.is_open() {
        assert_eq!(after.status, before.status, "{what}");
        assert_eq!(after.end_reason, before.end_reason, "{what}");
        for (id, message) in &after.messages {
            let claimed = matches!(message.delivery.as_deref(), Some("sending" | "sent"));
            let earlier = before.messages.get(id).and_then(|m| m.delivery.as_deref());
            if claimed && !matches!(earlier, Some("sending" | "sent")) {
                let allowed = match after.status {
                    SessionStatus::Completed => "closing",
                    SessionStatus::OptedOut => "opt_out_ack",
                    _ => "",
                };
                assert_eq!(message.role, allowed, "{what}");
            }
        }
    }
    if before.unverified && !matches!(event, Event::Confirm) {
        assert!(after.unverified, "{what}");
    }

    let outbound = || {
        after
            .messages
            .values()
            .filter(|m| m.direction == "outbound")
    };
    // A reminder the candidate has answered is no longer a prompt, also while it is in flight.
    let reminding = world
        .fixture
        .count("SELECT count(*) FROM messaging_sessions WHERE resume_pending")
        .await
        > 0;
    let open_prompts = outbound()
        .filter(|m| PROMPTS.contains(&m.role.as_str()))
        .filter(|m| m.role != "resume" || reminding)
        .filter(|m| matches!(m.delivery.as_deref(), Some("pending" | "sending")))
        .count();
    assert!(open_prompts <= 1, "{what}");

    let resumed = after
        .messages
        .values()
        .filter(|m| m.role == "resume_reply")
        .count();
    let questions: Vec<Uuid> = sqlx::query_scalar(
        "SELECT (q->>'id')::uuid FROM messaging_sessions,
             jsonb_array_elements(questions_snapshot) WITH ORDINALITY AS t(q, n) ORDER BY n",
    )
    .fetch_all(&mut *world.fixture.begin().await)
    .await
    .unwrap();
    let asked: BTreeSet<Uuid> = outbound()
        .filter(|m| m.role == "question")
        .filter_map(|m| m.question)
        .collect();
    let in_order: BTreeSet<Uuid> = questions.iter().take(asked.len()).copied().collect();
    assert_eq!(asked, in_order, "{what}");
    for question in &questions {
        let count = |role: &str| {
            outbound()
                .filter(|m| m.role == role && m.question == Some(*question))
                .count()
        };
        assert!(count("question") <= 1 + resumed, "{what}");
        assert!(count("follow_up") <= 1 + resumed, "{what}");
    }

    // Nothing written before the opening could be seen chooses or answers.
    let early = world
        .fixture
        .count(
            "SELECT count(*) FROM messaging_messages i
             WHERE i.direction = 'inbound' AND i.role NOT IN ('ignored', 'opt_out')
               AND i.received_at < date_trunc('second', (
                   SELECT first_claimed_at FROM messaging_messages o
                   WHERE o.session_id = i.session_id AND o.role = 'opening'
                   ORDER BY first_claimed_at LIMIT 1))",
        )
        .await;
    assert_eq!(early, 0, "{what}");

    let ledger = world
        .fixture
        .count("SELECT count(*) FROM privacy_consents WHERE source = 'screening'")
        .await;
    if world.kind == ChannelKind::Sms {
        assert_eq!(ledger, 0, "{what}");
    }
    // A grant's evidence is a `1` that was bound to an opening: a button, or a reply to one.
    // A reply to an opening in flight binds once the send's result is written.
    let bound = world.bound().await;
    let unbound = world
        .fixture
        .count(&format!(
            "SELECT count(*) FROM privacy_consents c
             WHERE c.source = 'screening' AND c.action = 'granted'
                 AND NOT EXISTS (SELECT 1 FROM messaging_messages m
                     WHERE m.id::text = c.evidence_message_id AND m.role = 'choice'
                         AND m.id::text = ANY (string_to_array('{}', ',')))",
            bound.join(",")
        ))
        .await;
    assert_eq!(unbound, 0, "{what}");

    if after.unverified {
        let active = world
            .fixture
            .count(
                "SELECT count(*) FROM (
                     SELECT DISTINCT ON (purpose) action, source FROM privacy_consents
                     ORDER BY purpose, occurred_at DESC, id DESC) latest
                 WHERE action = 'granted' AND source = 'screening'",
            )
            .await;
        assert_eq!(active, 0, "{what}");
    }
}

/// Runs the events in a new world and checks the properties after each one.
async fn run(kind: ChannelKind, enrolled: bool, events: &[Event]) {
    let mut world = World::new(kind, enrolled).await;
    let mut before = world.snapshot().await;
    for event in events {
        world.apply(event).await;
        let after = world.snapshot().await;
        check(&world, &before, &after, event).await;
        before = after;
    }
}

/// A question is not claimed while the acknowledgement of the choice is outstanding, so it cannot
/// be in flight when the window closes and a reminder takes its place.
#[tokio::test]
async fn a_closed_window_before_the_acknowledgement_asks_the_first_question_once() {
    let reply = |button| Event::Reply {
        say: Say::One,
        button,
        context: None,
        stale: false,
    };
    let events = [
        Event::Deliver,
        reply(true),
        Event::LeaveInFlight,
        Event::CloseWindow,
        Event::Deliver,
        reply(false),
        Event::RunTurns,
    ];
    for enrolled in [false, true] {
        run(ChannelKind::Whatsapp, enrolled, &events).await;
    }
}

#[test]
fn any_sequence_of_events_keeps_the_session_properties() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut runner = TestRunner::new(Config {
        cases: 32,
        failure_persistence: None,
        ..Config::default()
    });
    let strategy = (
        prop::sample::select(vec![ChannelKind::Whatsapp, ChannelKind::Sms]),
        any::<bool>(),
        prop::collection::vec(event(), 0..100),
    );
    let result = runner.run(&strategy, |(kind, enrolled, events)| {
        runtime.block_on(run(kind, enrolled, &events));
        Ok(())
    });
    if let Err(error) = result {
        panic!("{error}");
    }
}
