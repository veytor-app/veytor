//! The reminders of a booked interview (interview scheduling spec §5.7 and §7.8): the rows a
//! booking writes, and their delivery with a recording sender and a settable clock.

use ats_core::country_packs::CountryPackRegistry;
use ats_core::email::{EmailError, RecordedEmail, RecordingEmailSender};
use ats_core::ids::{CandidateId, ScheduledEventId};
use ats_core::privacy::erasure::{Erasure, Requester};
use ats_core::privacy::registry::CandidateRef;
use ats_core::queue::SchedulingReminderInput;
use ats_core::scheduling::booking::reminders::{self, Outcome, Settings, plan};
use ats_core::scheduling::booking::{ReminderOutcome, ReminderRecipient};
use jiff::SignedDuration;
use proptest::prelude::*;

use super::*;

/// The start of the interview the tests book, 26 hours after [`NOW`].
const START: &str = "2027-03-02T10:00:00Z";

struct Reminders {
    world: Arc<World>,
    ana: EligibleInterviewer,
    link: Link,
    event: ScheduledEventId,
    clock: Arc<Clock>,
    mail: Arc<RecordingEmailSender>,
    settings: Settings,
}

impl Reminders {
    async fn booked() -> Self {
        let world = World::new().await;
        let ana = world.interviewer("ana").await;
        let link = world.link(Who::One(ana.interviewer)).await;
        let booked = world.book(&link, at(START), &[&ana]).await.unwrap();
        let clock = Arc::new(Clock::at(NOW));
        let mail = Arc::new(RecordingEmailSender::new());
        let settings = Settings {
            sender: mail.clone(),
            public_origin: "https://ats.example.test".to_owned(),
            link_key: key(),
            seam: clock.clone(),
            lock_timeout: Duration::from_secs(60),
        };
        Self {
            world,
            ana,
            link,
            event: booked.event_id,
            clock,
            mail,
            settings,
        }
    }

    async fn id(&self, recipient: &str, offset: &str) -> Uuid {
        let event = self.event.as_uuid();
        self.world
            .value(&format!(
                "SELECT id FROM scheduled_event_reminders WHERE event_id = '{event}'
                 AND recipient = '{recipient}' AND offset_kind = '{offset}'"
            ))
            .await
            .parse()
            .unwrap()
    }

    /// `status/outcome_code` of one reminder.
    async fn row(&self, id: Uuid) -> String {
        self.world
            .value(&format!(
                "SELECT status || '/' || coalesce(outcome_code, '-')
                 FROM scheduled_event_reminders WHERE id = '{id}'"
            ))
            .await
    }

    fn input(&self, reminder_id: Uuid) -> SchedulingReminderInput {
        SchedulingReminderInput {
            organization_id: self.world.org.as_uuid(),
            reminder_id,
        }
    }

    async fn deliver(&self, id: Uuid) -> Outcome {
        reminders::deliver(&self.world.pool, &self.settings, self.input(id))
            .await
            .unwrap()
    }

    fn sent(&self) -> Vec<RecordedEmail> {
        self.mail.sent()
    }

    async fn candidate_email(&self) -> String {
        let id = self.link.candidate;
        self.world
            .value(&format!("SELECT email FROM candidates WHERE id = '{id}'"))
            .await
    }

    /// As if the invitation had last gone to `address`.
    async fn invited_at(&self, address: &str) {
        let id = self.link.id;
        let digest: String = key()
            .recipient_digest(
                ats_core::ids::SchedulingLinkId::from_uuid(id),
                "email",
                &address.to_lowercase(),
            )
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        self.world
            .sql(&format!(
                "UPDATE scheduling_links SET sent_to_digest = '\\x{digest}' WHERE id = '{id}'"
            ))
            .await;
    }

    async fn cancel(&self) {
        assert!(
            end(&self.world, &self.world.queue, self.event)
                .await
                .unwrap()
        );
    }

    async fn erase(&self) {
        erase(&self.world, self.link.candidate).await;
    }

    async fn revoke(&self) {
        let user = self.ana.interviewer.as_uuid();
        self.world
            .sql(&format!(
                "DELETE FROM business_unit_memberships WHERE user_id = '{user}'"
            ))
            .await;
    }
}

async fn erase(world: &World, candidate: Uuid) {
    let erasure =
        Erasure::new(world.pool.clone(), testing::digest_keys()).with_test_profiles(|country| {
            let mut profile = CountryPackRegistry::privacy_profile(country);
            profile.legal_hold_days = 0;
            profile
        });
    erasure.prepare().await.unwrap();
    let reference = CandidateRef {
        business_unit_id: world.unit,
        candidate_id: CandidateId::from_uuid(candidate),
        at: at(NOW),
    };
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    erasure
        .erase(&mut tx, &reference, Requester::Staff(world.owner), None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn rows(world: &World, event: ScheduledEventId) -> String {
    let event = event.as_uuid();
    world
        .value(&format!(
            "SELECT string_agg(recipient || ':' || offset_kind || ':' || channel || ':' || status
                 || ':' || coalesce(outcome_code, '-'), ' ' ORDER BY recipient, offset_kind DESC)
             FROM scheduled_event_reminders WHERE event_id = '{event}'"
        ))
        .await
}

#[tokio::test]
async fn a_booking_writes_four_reminders_and_enqueues_each_at_its_due_time() {
    let fixture = Reminders::booked().await;
    assert_eq!(
        rows(&fixture.world, fixture.event).await,
        "candidate:24h:email:pending:- candidate:1h:email:pending:- \
         interviewer:24h:email:pending:- interviewer:1h:email:pending:-"
    );
    let delays: Vec<u64> = fixture
        .world
        .reminders
        .jobs(&fixture.world.pool)
        .await
        .iter()
        .map(|(_, delay)| delay.as_secs())
        .collect();
    assert_eq!(delays, [2 * 3600, 2 * 3600, 25 * 3600, 25 * 3600]);
}

#[tokio::test]
async fn a_past_reminder_is_too_late_and_a_candidate_with_no_channel_gets_none() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let link = world.link(Who::One(ana.interviewer)).await;
    // 14 hours ahead.
    let soon = world
        .book(&link, at("2027-03-01T22:00:00Z"), &[&ana])
        .await
        .unwrap();
    assert_eq!(
        rows(&world, soon.event_id).await,
        "candidate:24h:email:skipped:too_late candidate:1h:email:pending:- \
         interviewer:24h:email:skipped:too_late interviewer:1h:email:pending:-"
    );

    let silent = world.link(Who::One(ana.interviewer)).await;
    world
        .sql(&format!(
            "UPDATE candidates SET email = NULL, linkedin_url = 'https://www.linkedin.com/in/example' WHERE id = '{}'",
            silent.candidate
        ))
        .await;
    let mut request = request(day("14:00"), &[&ana]);
    request.reminder_channel = ReminderChannel::None;
    let booked = world
        .book_with(&Clock::at(NOW), &world.queue, &silent, &request)
        .await
        .unwrap();
    assert_eq!(
        rows(&world, booked.event_id).await,
        "candidate:24h:none:skipped:no_channel candidate:1h:none:skipped:no_channel \
         interviewer:24h:email:pending:- interviewer:1h:email:pending:-"
    );
}

#[tokio::test]
async fn the_booking_link_goes_only_to_the_address_it_was_sent_to() {
    let fixture = Reminders::booked().await;
    let address = fixture.candidate_email().await;
    fixture.invited_at(&address).await;
    let day_before = fixture.id("candidate", "24h").await;
    assert_eq!(fixture.deliver(day_before).await, Outcome::Done);
    assert_eq!(fixture.row(day_before).await, "sent/-");
    let sent = fixture.sent();
    assert_eq!(sent[0].email.to()[0].address(), address);
    assert!(sent[0].email.text_body().contains("/schedule/open#token="));
    assert_eq!(
        sent[0].email.idempotency_key().as_str(),
        format!("scheduling-reminder.{day_before}")
    );
    // A second run of the task sends nothing.
    assert_eq!(fixture.deliver(day_before).await, Outcome::Done);
    assert_eq!(fixture.sent().len(), 1);

    let candidate = fixture.link.candidate;
    fixture
        .world
        .sql(&format!(
            "UPDATE candidates SET email = 'corrected@example.test' WHERE id = '{candidate}'"
        ))
        .await;
    let hour = fixture.id("candidate", "1h").await;
    assert_eq!(fixture.deliver(hour).await, Outcome::Done);
    let body = fixture.sent()[1].email.text_body().to_owned();
    assert!(body.contains("contact the"), "{body}");
    assert!(!body.contains("token="), "{body}");
    assert_eq!(
        fixture
            .world
            .value(
                "SELECT count(*) FROM audit_logs WHERE action = 'scheduling.reminder_sent'
                 AND details::text NOT LIKE '%@%'"
            )
            .await,
        "2"
    );
}

#[tokio::test]
async fn the_interviewer_is_reminded_only_while_they_have_access() {
    let fixture = Reminders::booked().await;
    let day_before = fixture.id("interviewer", "24h").await;
    assert_eq!(fixture.deliver(day_before).await, Outcome::Done);
    let sent = fixture.sent();
    assert_eq!(sent[0].email.to()[0].address(), "ana@example.test");
    assert!(sent[0].email.text_body().contains("Canary Candidate"));
    assert!(sent[0].email.text_body().contains("(Etc/UTC)"));

    fixture.revoke().await;
    let hour = fixture.id("interviewer", "1h").await;
    assert_eq!(fixture.deliver(hour).await, Outcome::Done);
    assert_eq!(fixture.row(hour).await, "failed/access_revoked");
    assert_eq!(fixture.sent().len(), 1);
    let candidate = fixture.id("candidate", "1h").await;
    assert_eq!(fixture.row(candidate).await, "pending/-");
}

#[tokio::test]
async fn nothing_is_sent_at_or_after_the_start() {
    let fixture = Reminders::booked().await;
    let first = fixture.id("candidate", "24h").await;
    fixture.clock.set(at(START));
    assert_eq!(fixture.deliver(first).await, Outcome::Done);
    assert_eq!(fixture.row(first).await, "skipped/too_late");

    // A retry after a failed first attempt.
    fixture.clock.set(at(NOW));
    let retried = fixture.id("candidate", "1h").await;
    fixture.mail.fail_next(EmailError::Unavailable);
    assert_eq!(fixture.deliver(retried).await, Outcome::Retry);
    assert_eq!(fixture.row(retried).await, "pending/-");
    fixture.clock.set(at(START));
    assert_eq!(fixture.deliver(retried).await, Outcome::Done);
    assert_eq!(fixture.row(retried).await, "skipped/too_late");

    // The start passes between the claim and the send.
    fixture.clock.set(at(NOW));
    let claimed = fixture.id("interviewer", "1h").await;
    let outcome = reminders::deliver_after_claim(
        &fixture.world.pool,
        &fixture.settings,
        fixture.input(claimed),
        async { fixture.clock.set(at(START)) },
    )
    .await
    .unwrap();
    assert_eq!(outcome, Outcome::Done);
    assert_eq!(fixture.row(claimed).await, "skipped/too_late");
    assert!(fixture.sent().is_empty());
}

/// A claimed reminder paused before its send across `change`.
async fn paused_across(
    fixture: &Reminders,
    recipient: &str,
    change: impl Future<Output = ()>,
    expected: &str,
) {
    let id = fixture.id(recipient, "24h").await;
    reminders::deliver_after_claim(
        &fixture.world.pool,
        &fixture.settings,
        fixture.input(id),
        change,
    )
    .await
    .unwrap();
    assert_eq!(fixture.row(id).await, expected);
    assert!(fixture.sent().is_empty());
}

#[tokio::test]
async fn a_cancel_between_the_claim_and_the_send_sends_nothing() {
    let fixture = Reminders::booked().await;
    paused_across(
        &fixture,
        "candidate",
        fixture.cancel(),
        "skipped/event_cancelled",
    )
    .await;
    assert_eq!(
        rows(&fixture.world, fixture.event)
            .await
            .matches(":skipped:event_cancelled")
            .count(),
        4
    );
}

#[tokio::test]
async fn an_erasure_between_the_claim_and_the_send_sends_nothing() {
    let fixture = Reminders::booked().await;
    paused_across(
        &fixture,
        "candidate",
        fixture.erase(),
        "skipped/candidate_erased",
    )
    .await;
}

#[tokio::test]
async fn a_lost_access_between_the_claim_and_the_send_sends_nothing() {
    let fixture = Reminders::booked().await;
    paused_across(
        &fixture,
        "interviewer",
        fixture.revoke(),
        "failed/access_revoked",
    )
    .await;
}

#[tokio::test]
async fn an_address_changed_between_the_claim_and_the_send_is_composed_anew() {
    let fixture = Reminders::booked().await;
    let id = fixture.id("candidate", "24h").await;
    let candidate = fixture.link.candidate;
    let outcome = reminders::deliver_after_claim(
        &fixture.world.pool,
        &fixture.settings,
        fixture.input(id),
        fixture.world.sql(&format!(
            "UPDATE candidates SET email = 'new@example.test' WHERE id = '{candidate}'"
        )),
    )
    .await
    .unwrap();
    assert_eq!(outcome, Outcome::Retry);
    assert!(fixture.sent().is_empty());
    assert_eq!(fixture.deliver(id).await, Outcome::Done);
    assert_eq!(
        fixture.sent()[0].email.to()[0].address(),
        "new@example.test"
    );
}

#[tokio::test]
async fn a_reminder_ends_failed_after_five_attempts() {
    let fixture = Reminders::booked().await;
    let id = fixture.id("candidate", "24h").await;
    for attempt in 1..=5 {
        fixture.mail.fail_next(EmailError::Unavailable);
        let expected = if attempt < 5 {
            Outcome::Retry
        } else {
            Outcome::Done
        };
        assert_eq!(fixture.deliver(id).await, expected, "attempt {attempt}");
    }
    assert_eq!(fixture.row(id).await, "failed/send_failed");
}

#[tokio::test]
async fn the_sweep_enqueues_only_a_due_reminder_whose_task_is_lost() {
    let fixture = Reminders::booked().await;
    fixture
        .world
        .sql("DELETE FROM test_scheduling_reminder_jobs")
        .await;
    // The interview is 26 hours ahead: the 24h rows are due at 2027-03-01T10:00:00Z.
    for (now, expected) in [("2027-03-01T10:14:00Z", 0), ("2027-03-01T10:15:00Z", 2)] {
        reminders::sweep(
            &fixture.world.pool,
            &fixture.world.reminders,
            at(now),
            Duration::from_secs(60),
        )
        .await
        .unwrap();
        let jobs = fixture.world.reminders.jobs(&fixture.world.pool).await;
        assert_eq!(jobs.len(), expected, "{now}");
    }
}

proptest! {
    /// Each recipient has one row for each offset, and a row that will be sent is due after the
    /// booking and before the start.
    #[test]
    fn a_plan_never_holds_a_reminder_that_is_past_or_at_the_start(
        ahead in 1_i64..3_000,
        with_email in any::<bool>(),
    ) {
        let booked_at = at(NOW);
        let start = booked_at + SignedDuration::from_mins(ahead);
        let channel = if with_email { ReminderChannel::Email } else { ReminderChannel::None };
        let planned = plan(start, channel, booked_at);
        for recipient in [ReminderRecipient::Candidate, ReminderRecipient::Interviewer] {
            let rows: Vec<_> = planned.iter().filter(|row| row.recipient == recipient).collect();
            prop_assert_eq!(rows.len(), 2);
            prop_assert_ne!(rows[0].offset, rows[1].offset);
        }
        for row in planned {
            prop_assert!(row.due_at < start);
            match row.skipped {
                None => prop_assert!(row.due_at > booked_at),
                Some(ReminderOutcome::TooLate) => prop_assert!(row.due_at <= booked_at),
                Some(other) => {
                    prop_assert_eq!(other, ReminderOutcome::NoChannel);
                    prop_assert_eq!(row.channel, ReminderChannel::None);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Step {
    /// Run the delivery of one of the four rows, with or without a failing send.
    Deliver {
        row: usize,
        fails: bool,
    },
    Cancel,
    Erase,
    /// Move the clock forward by this many hours.
    Advance(i64),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => (0..4_usize, any::<bool>()).prop_map(|(row, fails)| Step::Deliver { row, fails }),
        1 => Just(Step::Cancel),
        1 => Just(Step::Erase),
        3 => (1..12_i64).prop_map(Step::Advance),
    ]
}

/// Runs `steps` on one booking and checks what reached the sender after each.
async fn holds(steps: Vec<Step>) {
    let fixture = Reminders::booked().await;
    let mut ids = Vec::new();
    for recipient in ["candidate", "interviewer"] {
        for offset in ["24h", "1h"] {
            ids.push(fixture.id(recipient, offset).await);
        }
    }
    let mut now = at(NOW);
    let mut ended = false;
    let mut keys = std::collections::HashSet::new();
    for step in steps {
        let before = fixture.sent().len();
        match step {
            Step::Deliver { row, fails } => {
                if fails {
                    fixture.mail.fail_next(EmailError::Unavailable);
                }
                fixture.deliver(ids[row]).await;
            }
            Step::Cancel => {
                if !ended {
                    fixture.cancel().await;
                }
                ended = true;
            }
            Step::Erase => {
                fixture.erase().await;
                ended = true;
            }
            Step::Advance(hours) => {
                now += SignedDuration::from_hours(hours);
                fixture.clock.set(now);
            }
        }
        for message in &fixture.sent()[before..] {
            assert!(now < at(START), "sent at {now}");
            assert!(!ended, "sent after the interview ended");
            let key = message.email.idempotency_key().as_str().to_owned();
            assert!(keys.insert(key), "a reminder was sent twice");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    #[test]
    fn no_reminder_is_sent_twice_after_the_end_or_at_the_start(
        steps in proptest::collection::vec(step(), 1..24),
    ) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(holds(steps));
    }
}
