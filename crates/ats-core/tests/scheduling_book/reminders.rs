//! The reminders of a booked interview (interview scheduling spec §5.7 and §7.8): the rows a
//! booking writes, and their delivery with a recording sender and a settable clock.

use std::future::Future;
use std::pin::Pin;

use ats_core::candidates::ValidCandidate;
use ats_core::country_packs::CountryPackRegistry;
use ats_core::email::{EmailError, RecordedEmail, RecordingEmailSender};
use ats_core::ids::{CandidateId, ScheduledEventId, SchedulingLinkId};
use ats_core::messaging::SendFailure;
use ats_core::privacy::audit::Actor;
use ats_core::privacy::erasure::{Erasure, Requester};
use ats_core::privacy::registry::CandidateRef;
use ats_core::queue::{
    SchedulingInvitationInput, SchedulingInvitationQueue, SchedulingReminderInput,
};
use ats_core::repo;
use ats_core::scheduling::booking::change::{Change, Queues, change_booking};
use ats_core::scheduling::booking::reminders::{self, Outcome, Settings, plan};
use ats_core::scheduling::booking::{ReminderOutcome, ReminderRecipient, delivery, links, sweep};
use ats_core::scheduling::pools::Writer;
use ats_core::testing::scheduling_messages::RecordingSchedulingMessageQueue;
use jiff::SignedDuration;
use proptest::prelude::*;

use super::messaging::{NUMBER, chosen};
use super::*;

/// The start of the interview the tests book, 26 hours after [`NOW`].
const START: &str = "2094-03-02T10:00:00Z";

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
        Self::booked_on(ReminderChannel::Email).await
    }

    /// Booked with the candidate's reminders on `channel`.
    async fn booked_on(channel: ReminderChannel) -> Self {
        let world = World::new().await;
        let ana = world.interviewer("ana").await;
        let link = world.link(Who::One(ana.interviewer)).await;
        if channel != ReminderChannel::Email {
            world.reachable(&link).await;
        }
        let booked = world
            .book_with(
                &Clock::at(NOW),
                &world.queue,
                &link,
                &chosen(at(START), &ana, &link, channel),
            )
            .await
            .unwrap();
        let clock = Arc::new(Clock::at(NOW));
        let mail = Arc::new(RecordingEmailSender::new());
        let settings = Settings {
            sender: mail.clone(),
            public_origin: "https://ats.example.test".to_owned(),
            link_key: key(),
            seam: clock.clone(),
            lock_timeout: Duration::from_secs(60),
            messaging: Some(world.messaging()),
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
        self.id_of(self.event, recipient, offset).await
    }

    async fn id_of(&self, event: ScheduledEventId, recipient: &str, offset: &str) -> Uuid {
        let event = event.as_uuid();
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
                SchedulingLinkId::from_uuid(id),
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

    /// The candidate's own reschedule of `event`: the link opens again.
    async fn reschedule(
        &self,
        messages: &RecordingSchedulingMessageQueue,
        event: ScheduledEventId,
    ) {
        change_booking(
            &self.world.pool,
            Queues {
                sync: &self.world.queue,
                messages,
                messaging: None,
            },
            &self.link.context,
            Change::Reschedule,
            event,
            None,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
    }

    /// Books the open link again, at the reading of the fixture's clock.
    async fn rebook(&self, start: Timestamp, channel: ReminderChannel) -> ScheduledEventId {
        self.world
            .book_with(
                self.clock.as_ref(),
                &self.world.queue,
                &self.link,
                &chosen(start, &self.ana, &self.link, channel),
            )
            .await
            .unwrap()
            .event_id
    }

    /// A staff correction of the candidate's email, by the write every path uses.
    async fn correct_email(&self, email: &str) {
        let mut tx = testing::tenant_tx(&self.world.pool, self.world.org).await;
        let id = CandidateId::from_uuid(self.link.candidate);
        let before = repo::candidates::get_for_update(&mut tx, self.world.unit, id)
            .await
            .unwrap()
            .unwrap();
        let candidate = ValidCandidate {
            full_name: before.full_name.clone().unwrap(),
            email: Some(email.to_owned()),
            phone: before.phone.clone(),
            tax_id: None,
            linkedin_url: None,
            postal_code: None,
            country: before.country,
            locale: before.locale,
        };
        repo::candidates::update(
            &mut tx,
            &testing::digest_keys(),
            self.world.unit,
            id,
            &candidate,
            at(NOW),
            at("2030-01-01T00:00:00Z"),
        )
        .await
        .unwrap()
        .unwrap();
        tx.commit().await.unwrap();
    }

    /// A staff resend of the link, delivered: it is then bound to the current address.
    async fn resend(&self) {
        let mut tx = testing::tenant_tx(&self.world.pool, self.world.org).await;
        let writer = Writer {
            actor: Actor::User(self.world.owner),
            trace_id: None,
            now: at(NOW),
        };
        let id = SchedulingLinkId::from_uuid(self.link.id);
        links::resend(&mut tx, self.world.unit, id, None, &writer, &NoQueue, None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let settings = delivery::Settings {
            sender: self.mail.clone(),
            public_origin: self.settings.public_origin.clone(),
            link_key: key(),
            lock_timeout: Duration::from_secs(60),
            monotonic: Arc::new(std::time::Instant::now),
            messaging: None,
        };
        let input = SchedulingInvitationInput {
            organization_id: self.world.org.as_uuid(),
            link_id: self.link.id,
        };
        assert_eq!(
            delivery::deliver(&self.world.pool, &settings, input)
                .await
                .unwrap(),
            delivery::Outcome::Sent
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

/// The invitation job is not needed: the test runs the delivery itself.
struct NoQueue;

impl SchedulingInvitationQueue for NoQueue {
    fn enqueue<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        _input: &'a SchedulingInvitationInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

pub(super) async fn erase(world: &World, candidate: Uuid) {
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
        .book(&link, at("2094-03-01T22:00:00Z"), &[&ana])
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
async fn a_repeated_reminder_keeps_the_message_id_of_its_first_attempt() {
    let fixture = Reminders::booked().await;
    for recipient in ["candidate", "interviewer"] {
        let id = fixture.id(recipient, "24h").await;
        assert_eq!(fixture.deliver(id).await, Outcome::Done);
        // As if the worker had stopped after the send and before it wrote the outcome.
        fixture
            .world
            .sql(&format!(
                "UPDATE scheduled_event_reminders SET status = 'pending', outcome_code = NULL,
                 sent_at = NULL WHERE id = '{id}'"
            ))
            .await;
        assert_eq!(fixture.deliver(id).await, Outcome::Done);
    }
    let sent = fixture.sent();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0].message_id, sent[1].message_id);
    assert_eq!(sent[2].message_id, sent[3].message_id);
    assert_ne!(sent[0].message_id, sent[2].message_id);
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
async fn a_reschedule_ends_the_old_reminders_and_the_new_booking_has_its_own() {
    let fixture = Reminders::booked().await;
    let messages = RecordingSchedulingMessageQueue::create(&fixture.world.pool).await;
    let mut old = Vec::new();
    for recipient in ["candidate", "interviewer"] {
        for offset in ["24h", "1h"] {
            old.push(fixture.id(recipient, offset).await);
        }
    }

    fixture.reschedule(&messages, fixture.event).await;
    let next = fixture.rebook(day("14:00"), ReminderChannel::Email).await;

    assert_eq!(
        rows(&fixture.world, fixture.event).await,
        "candidate:24h:email:skipped:event_cancelled candidate:1h:email:skipped:event_cancelled \
         interviewer:24h:email:skipped:event_cancelled \
         interviewer:1h:email:skipped:event_cancelled"
    );
    for id in old {
        assert_eq!(fixture.deliver(id).await, Outcome::Done);
    }
    assert!(fixture.sent().is_empty());
    assert_eq!(
        rows(&fixture.world, next).await,
        "candidate:24h:email:pending:- candidate:1h:email:pending:- \
         interviewer:24h:email:pending:- interviewer:1h:email:pending:-"
    );
    let queued: Vec<Uuid> = fixture
        .world
        .reminders
        .jobs(&fixture.world.pool)
        .await
        .iter()
        .map(|(input, _)| input.reminder_id)
        .collect();
    assert_eq!(queued.len(), 8);
    for recipient in ["candidate", "interviewer"] {
        for offset in ["24h", "1h"] {
            let id = fixture.id_of(next, recipient, offset).await;
            assert!(queued.contains(&id), "{recipient} {offset} is not queued");
        }
    }
}

#[tokio::test]
async fn a_corrected_address_gets_no_booking_link_until_the_link_is_sent_to_it() {
    let fixture = Reminders::booked().await;
    let first = fixture.candidate_email().await;
    fixture.invited_at(&first).await;

    // A to B and back to A, with no resend.
    fixture.correct_email("second@example.test").await;
    fixture.correct_email(&first).await;
    let day_before = fixture.id("candidate", "24h").await;
    assert_eq!(fixture.deliver(day_before).await, Outcome::Done);
    let reminder = fixture.sent()[0].email.clone();
    assert_eq!(reminder.to()[0].address(), first);
    assert!(!reminder.text_body().contains("token="));

    // To B, and a resend to B.
    fixture.correct_email("second@example.test").await;
    fixture.resend().await;
    let hour = fixture.id("candidate", "1h").await;
    assert_eq!(fixture.deliver(hour).await, Outcome::Done);
    let reminder = fixture.sent().pop().unwrap().email;
    assert_eq!(reminder.to()[0].address(), "second@example.test");
    assert!(reminder.text_body().contains("/schedule/open#token="));
}

#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLogs {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn no_log_line_or_audit_row_of_a_reminder_holds_personal_data_a_token_or_its_text() {
    let fixture = Reminders::booked().await;
    let address = fixture.candidate_email().await;
    fixture.invited_at(&address).await;
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::info!("the capture works");

    for recipient in ["candidate", "interviewer"] {
        let id = fixture.id(recipient, "24h").await;
        fixture.mail.fail_next(EmailError::Unavailable);
        assert_eq!(fixture.deliver(id).await, Outcome::Retry);
        assert_eq!(fixture.deliver(id).await, Outcome::Done);
        assert_eq!(fixture.row(id).await, "sent/-");
    }

    let mut private = vec![
        address,
        "ana@example.test".to_owned(),
        "Canary Candidate".to_owned(),
        "Canary title".to_owned(),
        "token=".to_owned(),
    ];
    for message in fixture.sent() {
        let body = message.email.text_body();
        if let Some((_, rest)) = body.split_once("#token=") {
            private.push(rest.split_whitespace().next().unwrap().to_owned());
        }
        private.push(message.email.subject().to_owned());
        private.extend(
            body.lines()
                .map(str::trim)
                .filter(|line| line.len() > 20)
                .map(str::to_owned),
        );
    }
    let audit = fixture
        .world
        .value("SELECT string_agg(row_to_json(a)::text, ' ') FROM audit_logs a")
        .await;
    assert!(audit.contains("scheduling.reminder_sent"), "{audit}");
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("the capture works"));
    for private in private {
        assert!(!audit.contains(&private), "{private:?} in the audit log");
        assert!(!logs.contains(&private), "{private:?} in the logs");
    }
}

#[tokio::test]
async fn the_sweep_enqueues_only_a_due_reminder_whose_task_is_lost() {
    let fixture = Reminders::booked().await;
    fixture
        .world
        .sql("DELETE FROM test_scheduling_reminder_jobs")
        .await;
    // The interview is 26 hours ahead: the 24h rows are due at 2094-03-01T10:00:00Z.
    for (now, expected) in [("2094-03-01T10:14:00Z", 0), ("2094-03-01T10:15:00Z", 2)] {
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

/// The invitation queue of a sweep whose link part fails.
struct BrokenQueue;

impl SchedulingInvitationQueue for BrokenQueue {
    fn enqueue<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        _input: &'a SchedulingInvitationInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async { Err(DbError::Query("the queue is down".into())) })
    }
}

#[tokio::test]
async fn a_failed_link_sweep_does_not_hold_the_lost_work_of_another_organization() {
    let fixture = Reminders::booked().await;
    let world = fixture.world.neighbour().await;
    // This organization has only a lost invitation; the fixture's has a lost sync and reminders.
    let bea = world.interviewer("bea").await;
    let link = world.link(Who::One(bea.interviewer)).await;
    world
        .sql(&format!(
            "UPDATE scheduling_links SET invitation_delivery = 'pending',
                 updated_at = now() - INTERVAL '1 hour' WHERE id = '{}'",
            link.id
        ))
        .await;
    world
        .sql("DELETE FROM test_calendar_sync_jobs; DELETE FROM test_scheduling_reminder_jobs")
        .await;
    let messages = RecordingSchedulingMessageQueue::create(&world.pool).await;

    let swept = sweep::run_all(
        &world.pool,
        sweep::SweepQueues {
            invitations: Some(&BrokenQueue),
            syncs: &world.queue,
            messages: &messages,
            reminders: Some(&world.reminders),
        },
        at("2094-03-01T10:15:00Z"),
        Duration::from_secs(60),
    )
    .await;

    assert!(swept.is_err(), "the run is retried");
    let syncs = world.queue.jobs(&world.pool).await;
    assert_eq!(syncs.len(), 1, "the lost calendar sync");
    let reminders = world.reminders.jobs(&world.pool).await;
    assert_eq!(reminders.len(), 2, "the lost reminders");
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
    /// Run the delivery of one reminder of any booking, with or without a failing send.
    Deliver {
        row: usize,
        fails: bool,
    },
    /// Run the sweep, then every job it queued.
    Sweep,
    /// The candidate reschedules the confirmed interview.
    Reschedule,
    /// The candidate books the open link again, this many hours ahead: past its minimum notice.
    Rebook(i64),
    Cancel,
    Erase,
    /// Staff change the candidate's phone.
    ChangeNumber,
    /// The candidate's number is stopped.
    Stop,
    /// Move the clock forward by this many hours.
    Advance(i64),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => (0..64_usize, any::<bool>()).prop_map(|(row, fails)| Step::Deliver { row, fails }),
        2 => Just(Step::Sweep),
        3 => Just(Step::Reschedule),
        3 => (13..48_i64).prop_map(Step::Rebook),
        1 => Just(Step::Cancel),
        1 => Just(Step::Erase),
        1 => Just(Step::ChangeNumber),
        1 => Just(Step::Stop),
        3 => (1..12_i64).prop_map(Step::Advance),
    ]
}

/// One booking of the link.
struct Interview {
    event: ScheduledEventId,
    reminders: Vec<Uuid>,
    start: Timestamp,
    ended: bool,
}

async fn interview(fixture: &Reminders, event: ScheduledEventId, start: Timestamp) -> Interview {
    let mut reminders = Vec::new();
    for recipient in ["candidate", "interviewer"] {
        for offset in ["24h", "1h"] {
            reminders.push(fixture.id_of(event, recipient, offset).await);
        }
    }
    Interview {
        event,
        reminders,
        start,
        ended: false,
    }
}

/// Runs `steps` from one booking and checks what reached the sender after each.
async fn holds(steps: Vec<Step>, channel: ReminderChannel) {
    let fixture = Reminders::booked_on(channel).await;
    let messages = RecordingSchedulingMessageQueue::create(&fixture.world.pool).await;
    let mut interviews = vec![interview(&fixture, fixture.event, at(START)).await];
    let mut now = at(NOW);
    let mut open = false;
    let mut erased = false;
    // The page offers the channel no more once the number changed or was stopped.
    let mut offered = channel;
    let mut reschedules = 0;
    let mut keys = std::collections::HashSet::new();
    for step in steps {
        let before = fixture.sent().len();
        let messages_before = fixture.world.whatsapp.sends().len();
        let current = interviews.len() - 1;
        match step {
            Step::Deliver { row, fails } => {
                if fails {
                    fixture.mail.fail_next(EmailError::Unavailable);
                    fixture.world.whatsapp.fail_next(1, SendFailure::Retryable);
                }
                let ids: Vec<Uuid> = interviews
                    .iter()
                    .flat_map(|i| i.reminders.iter().copied())
                    .collect();
                fixture.deliver(ids[row % ids.len()]).await;
            }
            Step::Sweep => {
                fixture
                    .world
                    .sql("DELETE FROM test_scheduling_reminder_jobs")
                    .await;
                reminders::sweep(
                    &fixture.world.pool,
                    &fixture.world.reminders,
                    now,
                    Duration::from_secs(60),
                )
                .await
                .unwrap();
                for (input, _) in fixture.world.reminders.jobs(&fixture.world.pool).await {
                    fixture.deliver(input.reminder_id).await;
                }
            }
            Step::Reschedule => {
                if !interviews[current].ended && !erased && reschedules < 3 {
                    fixture
                        .reschedule(&messages, interviews[current].event)
                        .await;
                    interviews[current].ended = true;
                    open = true;
                    reschedules += 1;
                }
            }
            Step::Rebook(ahead) => {
                if open && !erased {
                    let start = now + SignedDuration::from_hours(ahead);
                    let event = fixture.rebook(start, offered).await;
                    interviews.push(interview(&fixture, event, start).await);
                    open = false;
                }
            }
            Step::Cancel => {
                if !interviews[current].ended {
                    assert!(
                        end(
                            &fixture.world,
                            &fixture.world.queue,
                            interviews[current].event
                        )
                        .await
                        .unwrap()
                    );
                    interviews[current].ended = true;
                }
            }
            Step::Erase => {
                fixture.erase().await;
                erased = true;
                // Erasure cancels the confirmed interview itself.
                interviews[current].ended = true;
            }
            Step::ChangeNumber => {
                if !erased {
                    fixture.world.phone(&fixture.link, "+5511999980042").await;
                    offered = ReminderChannel::Email;
                }
            }
            Step::Stop => {
                fixture.world.stop(NUMBER).await;
                offered = ReminderChannel::Email;
            }
            Step::Advance(hours) => {
                now += SignedDuration::from_hours(hours);
                fixture.clock.set(now);
            }
        }
        for message in &fixture.sent()[before..] {
            let key = message.email.idempotency_key().as_str().to_owned();
            let of = interviews
                .iter()
                .find(|i| {
                    i.reminders
                        .iter()
                        .any(|id| key == format!("scheduling-reminder.{id}"))
                })
                .expect("a reminder of a booking");
            assert!(now < of.start, "sent at {now}");
            assert!(!of.ended && !erased, "sent after the interview ended");
            assert!(keys.insert(key), "a reminder was sent twice");
        }
        for _ in &fixture.world.whatsapp.sends()[messages_before..] {
            // A skipped row of an earlier booking can never send, so it is this one's.
            let of = &interviews[interviews.len() - 1];
            assert!(now < of.start, "sent at {now}");
            assert!(!of.ended && !erased, "sent after the interview ended");
        }
        // Each message is one row that ended `sent`, so no reminder went twice.
        let messages = fixture.sent().len() + fixture.world.whatsapp.sends().len();
        assert_eq!(
            fixture
                .world
                .value("SELECT count(*) FROM scheduled_event_reminders WHERE status = 'sent'")
                .await,
            messages.to_string()
        );
    }
    // One row of each kind for each booking, so one message at most.
    assert_eq!(
        fixture
            .world
            .value(
                "SELECT concat_ws('/', count(*), count(DISTINCT (event_id, recipient, offset_kind)))
                 FROM scheduled_event_reminders"
            )
            .await,
        format!("{0}/{0}", 4 * interviews.len())
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    #[test]
    fn no_reminder_is_sent_twice_after_the_end_or_at_the_start(
        steps in proptest::collection::vec(step(), 1..32),
        channel in prop_oneof![Just(ReminderChannel::Email), Just(ReminderChannel::Whatsapp)],
    ) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(holds(steps, channel));
    }
}
