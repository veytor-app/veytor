//! The interview messages by WhatsApp and SMS (interview scheduling spec §7.4, §7.8 and §7.11):
//! the reminder choice of a booking, the delivery of each message through `FakeChannel`, and the
//! fallbacks to email.

use ats_core::ai::ManualClock;
use ats_core::email::RecordingEmailSender;
use ats_core::ids::{CandidateId, ScheduledEventId, SchedulingLinkId};
use ats_core::messaging::SendFailure;
use ats_core::messaging::accounts::encrypt_secret;
use ats_core::privacy::audit::Actor;
use ats_core::queue::{
    SchedulingInvitationInput, SchedulingInvitationQueue, SchedulingMessage,
    SchedulingMessageInput, SchedulingReminderInput,
};
use ats_core::scheduling::booking::change::{Queues, cancel_interview};
use ats_core::scheduling::booking::messaging::{consent_text, hint};
use ats_core::scheduling::booking::{delivery, links, messages, reminders, state};
use ats_core::scheduling::pools::Writer;
use ats_core::testing::scheduling_messages::RecordingSchedulingMessageQueue;

use super::*;

use ats_core::ids::ApplicationId;
use std::sync::Mutex;

pub(super) const NUMBER: &str = "+5511999990042";
/// Another number with the same last two digits.
const SAME_HINT: &str = "+5511999980042";
const ORIGIN: &str = "https://ats.example.test";
const START: &str = "2094-03-02T10:00:00Z";

/// A booking with the candidate's reminders on `channel`, with the offer the page would send.
pub(super) fn chosen(
    start: Timestamp,
    ana: &EligibleInterviewer,
    link: &Link,
    channel: ReminderChannel,
) -> BookingRequest {
    BookingRequest {
        reminder_channel: channel,
        reminder_offer: matches!(channel, ReminderChannel::Whatsapp | ReminderChannel::Sms).then(
            || {
                key().reminder_offer(
                    SchedulingLinkId::from_uuid(link.id),
                    1,
                    channel.as_str(),
                    NUMBER,
                )
            },
        ),
        ..request(start, &[ana])
    }
}

struct NoInvitations;

impl SchedulingInvitationQueue for NoInvitations {
    fn enqueue<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        _input: &'a SchedulingInvitationInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

impl World {
    /// A job in Brazil, an enrolled phone, and an active `WhatsApp` account with every template.
    pub(super) async fn reachable(&self, link: &Link) {
        self.sql("UPDATE jobs SET location_country_code = 'BR'")
            .await;
        self.phone(link, NUMBER).await;
        self.enrol(link).await;
        self.account("whatsapp").await;
    }

    pub(super) async fn phone(&self, link: &Link, number: &str) {
        self.sql(&format!(
            "UPDATE candidates SET phone = '{number}', phone_digest = sha256('{number}')
             WHERE id = '{}'",
            link.candidate
        ))
        .await;
    }

    async fn enrol(&self, link: &Link) {
        self.sql(&format!(
            "UPDATE candidates SET phone_enrolled_at = now(), phone_enrollment_seq = 1
             WHERE id = '{}'",
            link.candidate
        ))
        .await;
    }

    fn sealed(&self, column: &'static str) -> String {
        let token = Secret::new("provider-token".to_owned());
        encrypt_secret(Some(&secret_keys()), self.org, column, &token)
            .unwrap()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    async fn account(&self, kind: &str) {
        let sealed = self.sealed("access_secret");
        let webhook = self.sealed("webhook_secret");
        let templates = if kind == "whatsapp" {
            let languages = r#""languages": {"en-US": "en_US", "pt-BR": "pt_BR"}"#;
            [
                "interview_invitation",
                "interview_confirmation",
                "interview_cancelled",
                "interview_reminder",
            ]
            .map(|name| format!(r#""{name}": {{"name": "{name}", {languages}}}"#))
            .join(",")
        } else {
            String::new()
        };
        let adapter = if kind == "whatsapp" {
            "whatsapp_cloud"
        } else {
            "twilio"
        };
        let extra = if kind == "whatsapp" {
            (
                "webhook_secret, webhook_secret_digest, verify_token,",
                format!(
                    "decode('{webhook}', 'hex'), decode(repeat('ab', 32), 'hex'),
                     decode(repeat('12', 40), 'hex'),"
                ),
            )
        } else {
            ("", String::new())
        };
        self.sql(&format!(
            "INSERT INTO messaging_channel_accounts
                (id, organization_id, kind, adapter, display_name, sender_id,
                 provider_account_id, access_secret, {} templates, created_at, updated_at)
             VALUES (gen_random_uuid(), '{}', '{kind}', '{adapter}', '{kind}', '15550000000',
                 'AC1', decode('{sealed}', 'hex'), {} '{{{templates}}}'::jsonb, now(), now())",
            extra.0,
            self.org.as_uuid(),
            extra.1,
        ))
        .await;
    }

    pub(super) async fn stop(&self, number: &str) {
        for kind in [ChannelKind::Whatsapp, ChannelKind::Sms] {
            let digest: String = self
                .messaging()
                .hash_key
                .address_digest(self.org, kind, number)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            self.sql(&format!(
                "INSERT INTO messaging_suppressions
                    (organization_id, channel, address_hash, source, created_at)
                 VALUES ('{}', '{kind}', '\\x{digest}', 'provider', now())
                 ON CONFLICT DO NOTHING",
                self.org.as_uuid()
            ))
            .await;
        }
    }
}

struct Booked {
    world: Arc<World>,
    link: Link,
    event: ScheduledEventId,
    mail: Arc<RecordingEmailSender>,
}

impl Booked {
    /// Booked with the reminders on `WhatsApp`, 26 hours ahead.
    async fn on_whatsapp() -> Self {
        let world = World::new().await;
        let ana = world.interviewer("ana").await;
        let link = world.link(Who::One(ana.interviewer)).await;
        world.reachable(&link).await;
        Self::book(world, link, &ana).await
    }

    async fn book(world: Arc<World>, link: Link, ana: &EligibleInterviewer) -> Self {
        let request = chosen(at(START), ana, &link, ReminderChannel::Whatsapp);
        let booked = world
            .book_with(&Clock::at(NOW), &world.queue, &link, &request)
            .await
            .unwrap();
        Self {
            world,
            link,
            event: booked.event_id,
            mail: Arc::new(RecordingEmailSender::new()),
        }
    }

    async fn reminder(&self) -> Uuid {
        let event = self.event.as_uuid();
        self.world
            .value(&format!(
                "SELECT id FROM scheduled_event_reminders WHERE event_id = '{event}'
                 AND recipient = 'candidate' AND offset_kind = '24h'"
            ))
            .await
            .parse()
            .unwrap()
    }

    async fn row(&self, id: Uuid) -> String {
        self.world
            .value(&format!(
                "SELECT status || '/' || coalesce(outcome_code, '-')
                 FROM scheduled_event_reminders WHERE id = '{id}'"
            ))
            .await
    }

    fn settings(&self, now: &str) -> reminders::Settings {
        reminders::Settings {
            sender: self.mail.clone(),
            public_origin: ORIGIN.to_owned(),
            link_key: key(),
            seam: Arc::new(Clock::at(now)),
            lock_timeout: Duration::from_secs(60),
            messaging: Some(self.world.messaging()),
        }
    }

    /// Delivers the candidate's first reminder, with `meanwhile` run between claim and send.
    async fn remind_after(
        &self,
        meanwhile: impl Future<Output = ()>,
    ) -> (Uuid, reminders::Outcome) {
        let id = self.reminder().await;
        let input = SchedulingReminderInput {
            organization_id: self.world.org.as_uuid(),
            reminder_id: id,
        };
        let outcome =
            reminders::deliver_after_claim(&self.world.pool, &self.settings(NOW), input, meanwhile)
                .await
                .unwrap();
        (id, outcome)
    }

    async fn remind(&self) -> (Uuid, reminders::Outcome) {
        self.remind_after(std::future::ready(())).await
    }

    async fn audit(&self) -> String {
        self.world
            .value("SELECT string_agg(details::text, ' ' ORDER BY occurred_at) FROM audit_logs")
            .await
    }

    async fn drop_email(&self) {
        self.world
            .sql(&format!(
                "UPDATE candidates SET email = NULL WHERE id = '{}'",
                self.link.candidate
            ))
            .await;
    }

    fn message_settings(&self) -> messages::Settings {
        messages::Settings {
            sender: self.mail.clone(),
            public_origin: ORIGIN.to_owned(),
            link_key: key(),
            clock: Arc::new(ManualClock::new(at(NOW))),
            lock_timeout: Duration::from_secs(60),
            messaging: Some(self.world.messaging()),
        }
    }

    async fn message(&self, message: SchedulingMessage) -> messages::Outcome {
        let input = SchedulingMessageInput {
            organization_id: self.world.org.as_uuid(),
            event_id: self.event.as_uuid(),
            message,
        };
        messages::deliver(&self.world.pool, &self.message_settings(), input)
            .await
            .unwrap()
    }

    async fn written(&self) {
        self.world
            .sql(
                "UPDATE scheduled_events SET calendar_sync = 'synced',
                     video_url = 'https://meet.example.test/x'",
            )
            .await;
    }

    async fn cancel_by_team(&self) -> RecordingSchedulingMessageQueue {
        let queue = RecordingSchedulingMessageQueue::create(&self.world.pool).await;
        let messaging = self.world.messaging();
        let mut tx = testing::tenant_tx(&self.world.pool, self.world.org).await;
        cancel_interview(
            &mut tx,
            Queues {
                sync: &self.world.queue,
                messages: &queue,
                messaging: Some(&messaging),
            },
            self.world.unit,
            self.event,
            false,
            &writer(&self.world),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        queue
    }
}

fn writer(world: &World) -> Writer {
    Writer {
        actor: Actor::User(world.owner),
        trace_id: None,
        now: at(NOW),
    }
}

/// The template name and parameters of each `WhatsApp` send.
fn sent(world: &World) -> Vec<(String, Vec<String>)> {
    world
        .whatsapp
        .sends()
        .into_iter()
        .map(|send| {
            assert_eq!(send.recipient, NUMBER);
            match send.body {
                RecordedBody::Template {
                    name, parameters, ..
                } => (name, parameters),
                RecordedBody::Text(_) => panic!("WhatsApp takes templates only"),
            }
        })
        .collect()
}

#[tokio::test]
async fn a_booking_binds_the_number_and_its_audit_row_names_the_text_only() {
    let booked = Booked::on_whatsapp().await;

    let stored = booked
        .world
        .value(
            "SELECT concat_ws('/', reminder_channel, octet_length(reminder_destination))
             FROM scheduled_events",
        )
        .await;
    assert_eq!(stored, "whatsapp/32");
    let audit = booked
        .world
        .value("SELECT details::text FROM audit_logs WHERE action = 'scheduling.booked'")
        .await;
    assert!(
        audit.contains(r#""reminder_channel": "whatsapp""#),
        "{audit}"
    );
    assert!(
        audit.contains("scheduling/reminder_channel_consent.en-US.txt"),
        "{audit}"
    );
    let offer = key().reminder_offer(
        SchedulingLinkId::from_uuid(booked.link.id),
        1,
        "whatsapp",
        NUMBER,
    );
    for leaked in [NUMBER, "•• •• 42", offer.as_str()] {
        assert!(!audit.contains(leaked), "{leaked} in {audit}");
    }
}

#[tokio::test]
async fn an_offer_that_no_longer_holds_books_nothing() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let link = world.link(Who::One(ana.interviewer)).await;
    world.reachable(&link).await;
    let honest = chosen(at(START), &ana, &link, ReminderChannel::Whatsapp);
    let book = async |request: &BookingRequest| {
        world
            .book_with(&Clock::at(NOW), &world.queue, &link, request)
            .await
    };
    let changed = |result| {
        assert!(
            matches!(result, Err(BookingError::ReminderDestinationChanged)),
            "{result:?}"
        );
    };

    // Another number with the same last two digits, then none at all.
    world.phone(&link, SAME_HINT).await;
    changed(book(&honest).await);
    world
        .sql(&format!(
            "UPDATE candidates SET phone = NULL, phone_digest = NULL, phone_enrolled_at = NULL,
             phone_enrollment_seq = NULL WHERE id = '{}'",
            link.candidate
        ))
        .await;
    changed(book(&honest).await);
    world.phone(&link, NUMBER).await;

    // An offer of another link version, and of the other channel.
    let offer = |version, channel| {
        Some(key().reminder_offer(
            SchedulingLinkId::from_uuid(link.id),
            version,
            channel,
            NUMBER,
        ))
    };
    for reminder_offer in [offer(2, "whatsapp"), offer(1, "sms"), None] {
        changed(
            book(&BookingRequest {
                reminder_offer,
                ..honest.clone()
            })
            .await,
        );
    }
    // A channel the page does not offer: no SMS in Brazil, and a stopped number.
    let refused = |result| {
        assert!(
            matches!(result, Err(BookingError::ReminderChannelRefused)),
            "{result:?}"
        );
    };
    refused(book(&chosen(at(START), &ana, &link, ReminderChannel::Sms)).await);
    world.stop(NUMBER).await;
    refused(book(&honest).await);
    world.assert_untouched(&link).await;
}

#[tokio::test]
async fn the_page_offers_a_channel_only_while_all_of_its_conditions_hold() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let link = world.link(Who::One(ana.interviewer)).await;
    world.reachable(&link).await;
    let messaging = world.messaging();
    let offered = async || {
        state::read(&world.pool, &link.context, Some(&messaging), &key())
            .await
            .unwrap()
            .unwrap()
            .messaging
    };

    let found = offered().await;
    let [choice] = found.as_slice() else {
        panic!("one messaging channel");
    };
    assert_eq!(choice.channel, ReminderChannel::Whatsapp);
    assert_eq!(choice.destination_hint, hint(NUMBER));
    assert_eq!(
        choice.consent_text,
        consent_text(
            ats_core::country_packs::CountryCode::parse("BR").unwrap(),
            ats_core::country_packs::NoticeLocale::EnUs,
            "booking",
            NUMBER
        )
    );
    assert!(choice.consent_text.contains("•• •• 42"));
    assert!(!choice.consent_text.contains("9999"));

    // The pack of a job in the United States does not list WhatsApp.
    world
        .sql("UPDATE jobs SET location_country_code = 'US'")
        .await;
    assert!(offered().await.is_empty());
    world
        .sql("UPDATE jobs SET location_country_code = 'BR'")
        .await;
    world
        .sql(&format!(
            "UPDATE candidates SET phone = NULL, phone_digest = NULL, phone_enrolled_at = NULL,
             phone_enrollment_seq = NULL WHERE id = '{}'",
            link.candidate
        ))
        .await;
    assert!(offered().await.is_empty());
    world.phone(&link, NUMBER).await;
    assert_eq!(offered().await.len(), 1);
    world.stop(NUMBER).await;
    assert!(offered().await.is_empty());
    world.sql("DELETE FROM messaging_suppressions").await;
    assert_eq!(offered().await.len(), 1);
    world
        .sql("UPDATE messaging_channel_accounts SET status = 'disabled'")
        .await;
    assert!(offered().await.is_empty());
}

#[tokio::test]
async fn a_whatsapp_reminder_is_the_template_without_a_booking_link() {
    let booked = Booked::on_whatsapp().await;

    let (id, outcome) = booked.remind().await;

    assert_eq!(outcome, reminders::Outcome::Done);
    assert_eq!(booked.row(id).await, "sent/-");
    let sends = sent(&booked.world);
    let [(name, parameters)] = sends.as_slice() else {
        panic!("one message: {sends:?}");
    };
    assert_eq!(name, "interview_reminder");
    assert_eq!(parameters.len(), 3);
    assert!(!format!("{parameters:?}").contains("/schedule/"));
    assert!(booked.mail.sent().is_empty());
    let audit = booked.audit().await;
    assert!(audit.contains(r#""channel": "whatsapp""#), "{audit}");
    assert!(!audit.contains("99999"), "{audit}");
}

#[tokio::test]
async fn an_sms_reminder_is_the_pack_text() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let link = world.link(Who::One(ana.interviewer)).await;
    world.phone(&link, NUMBER).await;
    world.account("sms").await;
    let request = chosen(at(START), &ana, &link, ReminderChannel::Sms);
    let event = world
        .book_with(&Clock::at(NOW), &world.queue, &link, &request)
        .await
        .unwrap()
        .event_id;
    let booked = Booked {
        world,
        link,
        event,
        mail: Arc::new(RecordingEmailSender::new()),
    };

    let (id, _) = booked.remind().await;

    assert_eq!(booked.row(id).await, "sent/-");
    let sends = booked.world.sms.sends();
    let RecordedBody::Text(text) = &sends[0].body else {
        panic!("SMS takes text");
    };
    assert!(
        text.starts_with("Your interview for Example job is in 24 hours: "),
        "{text}"
    );
    assert!(!text.contains("/schedule/"), "{text}");
}

#[tokio::test]
async fn a_messaging_reminder_that_cannot_go_goes_by_email_and_says_why() {
    for (change, outcome) in [
        (
            format!("UPDATE candidates SET phone = '{SAME_HINT}'"),
            "destination_changed_fallback_email",
        ),
        (
            "UPDATE candidates SET phone = NULL, phone_digest = NULL, phone_enrolled_at = NULL,
             phone_enrollment_seq = NULL"
                .to_owned(),
            "destination_changed_fallback_email",
        ),
        (
            "UPDATE messaging_channel_accounts SET status = 'disabled'".to_owned(),
            "channel_unavailable_fallback_email",
        ),
        (
            "UPDATE messaging_channel_accounts SET templates = '{}'".to_owned(),
            "channel_unavailable_fallback_email",
        ),
        (String::new(), "suppressed_fallback_email"),
    ] {
        let booked = Booked::on_whatsapp().await;
        if change.is_empty() {
            booked.world.stop(NUMBER).await;
        } else {
            booked.world.sql(&change).await;
        }

        let (id, _) = booked.remind().await;

        assert_eq!(booked.row(id).await, format!("sent/{outcome}"));
        assert!(booked.world.whatsapp.sends().is_empty(), "{outcome}");
        let mail = booked.mail.sent();
        // No invitation was sent to this address: the email holds no token.
        assert!(!mail[0].email.text_body().contains("token="), "{outcome}");
        assert!(booked.audit().await.contains(outcome));
    }
}

#[tokio::test]
async fn a_fallback_without_an_email_sends_nothing() {
    let booked = Booked::on_whatsapp().await;
    booked.drop_email().await;
    booked.world.phone(&booked.link, SAME_HINT).await;

    let (id, _) = booked.remind().await;

    assert_eq!(booked.row(id).await, "skipped/no_address");
    assert!(booked.world.whatsapp.sends().is_empty());
    assert!(booked.mail.sent().is_empty());
}

#[tokio::test]
async fn a_change_between_the_claim_and_the_send_reaches_no_provider() {
    for change in [
        format!("UPDATE candidates SET phone = '{SAME_HINT}'"),
        "UPDATE messaging_channel_accounts SET status = 'disabled'".to_owned(),
    ] {
        let booked = Booked::on_whatsapp().await;
        let (id, outcome) = booked.remind_after(booked.world.sql(&change)).await;
        assert_eq!(outcome, reminders::Outcome::Retry, "{change}");
        assert_eq!(booked.row(id).await, "pending/-");
        assert!(booked.world.whatsapp.sends().is_empty(), "{change}");
    }

    let booked = Booked::on_whatsapp().await;
    let (id, _) = booked.remind_after(booked.world.stop(NUMBER)).await;
    assert!(booked.world.whatsapp.sends().is_empty());
    assert_eq!(booked.row(id).await, "pending/-");

    let booked = Booked::on_whatsapp().await;
    let (id, _) = booked
        .remind_after(async {
            booked.cancel_by_team().await;
        })
        .await;
    assert_eq!(booked.row(id).await, "skipped/event_cancelled");
    assert!(booked.world.whatsapp.sends().is_empty());
}

#[tokio::test]
async fn no_messaging_reminder_is_sent_at_or_after_the_start() {
    let booked = Booked::on_whatsapp().await;
    let id = booked.reminder().await;
    let input = SchedulingReminderInput {
        organization_id: booked.world.org.as_uuid(),
        reminder_id: id,
    };

    reminders::deliver(&booked.world.pool, &booked.settings(START), input)
        .await
        .unwrap();

    assert_eq!(booked.row(id).await, "skipped/too_late");
    assert!(booked.world.whatsapp.sends().is_empty());
}

#[tokio::test]
async fn a_stop_the_provider_reports_is_kept_and_the_retry_goes_by_email() {
    let booked = Booked::on_whatsapp().await;
    booked.world.whatsapp.fail_next(1, SendFailure::OptedOut);

    let (id, outcome) = booked.remind().await;
    assert_eq!(outcome, reminders::Outcome::Retry);
    booked.remind().await;

    assert_eq!(booked.row(id).await, "sent/suppressed_fallback_email");
    assert!(booked.world.whatsapp.sends().is_empty());
    assert_eq!(booked.mail.sent().len(), 1);
}

#[tokio::test]
async fn a_candidate_without_an_email_is_confirmed_and_told_of_a_cancel_by_message() {
    let booked = Booked::on_whatsapp().await;
    booked.drop_email().await;
    booked.written().await;

    booked.message(SchedulingMessage::Confirmation).await;

    let event = booked
        .world
        .value(
            "SELECT concat_ws('/', confirmation_delivery, confirmation_channel)
             FROM scheduled_events",
        )
        .await;
    assert_eq!(event, "sent/whatsapp");

    let queue = booked.cancel_by_team().await;
    assert_eq!(queue.jobs(&booked.world.pool).await.len(), 1);
    booked.message(SchedulingMessage::CancelledByTeam).await;

    let sends = sent(&booked.world);
    let names: Vec<&str> = sends.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["interview_confirmation", "interview_cancelled"]);
    assert_eq!(sends[0].1[2], "https://meet.example.test/x");
    assert_eq!(sends[1].1.len(), 2);
    assert!(!format!("{sends:?}").contains("/schedule/"));
    assert_eq!(
        booked
            .world
            .value("SELECT candidate_notified FROM scheduled_events")
            .await,
        "true"
    );
}

#[tokio::test]
async fn without_a_channel_a_cancel_says_that_nobody_was_told() {
    let booked = Booked::on_whatsapp().await;
    booked.drop_email().await;
    booked.world.stop(NUMBER).await;
    booked.written().await;

    booked.message(SchedulingMessage::Confirmation).await;
    let queue = booked.cancel_by_team().await;

    assert!(queue.jobs(&booked.world.pool).await.is_empty());
    assert_eq!(
        booked
            .world
            .value(
                "SELECT concat_ws('/', confirmation_delivery, candidate_notified)
                 FROM scheduled_events"
            )
            .await,
        "skipped/f"
    );
    assert!(booked.world.whatsapp.sends().is_empty());
}

/// A candidate with an enrolled phone and no email, and a resend of their link.
struct Invited {
    world: Arc<World>,
    link: Link,
}

impl Invited {
    async fn new() -> Self {
        let world = World::new().await;
        let ana = world.interviewer("ana").await;
        let link = world.link(Who::One(ana.interviewer)).await;
        world.reachable(&link).await;
        world
            .sql(&format!(
                "UPDATE candidates SET email = NULL WHERE id = '{}'",
                link.candidate
            ))
            .await;
        Self { world, link }
    }

    /// `channel/delivery` after a resend.
    async fn resend(&self) -> String {
        let messaging = self.world.messaging();
        let mut tx = testing::tenant_tx(&self.world.pool, self.world.org).await;
        links::resend(
            &mut tx,
            self.world.unit,
            SchedulingLinkId::from_uuid(self.link.id),
            None,
            &writer(&self.world),
            &NoInvitations,
            Some(&messaging),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        self.stored().await
    }

    async fn stored(&self) -> String {
        self.world
            .value(&format!(
                "SELECT invitation_channel || '/' || invitation_delivery
                 FROM scheduling_links WHERE id = '{}'",
                self.link.id
            ))
            .await
    }

    async fn deliver(&self) -> delivery::Outcome {
        let settings = delivery::Settings {
            sender: Arc::new(RecordingEmailSender::new()),
            public_origin: ORIGIN.to_owned(),
            link_key: key(),
            lock_timeout: Duration::from_secs(60),
            monotonic: Arc::new(std::time::Instant::now),
            messaging: Some(self.world.messaging()),
        };
        let input = SchedulingInvitationInput {
            organization_id: self.world.org.as_uuid(),
            link_id: self.link.id,
        };
        delivery::deliver(&self.world.pool, &settings, input)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn an_enrolled_phone_gets_the_invitation_with_a_link_that_works() {
    let invited = Invited::new().await;
    assert_eq!(invited.resend().await, "whatsapp/pending");

    assert_eq!(invited.deliver().await, delivery::Outcome::Sent);

    assert_eq!(invited.stored().await, "whatsapp/sent");
    let sends = sent(&invited.world);
    let (name, parameters) = &sends[0];
    assert_eq!(name, "interview_invitation");
    let token = parameters[2]
        .strip_prefix("https://ats.example.test/schedule/open#token=")
        .expect("a booking link");
    assert!(
        access::verify(&invited.world.pool, &key(), token)
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_phone_that_is_not_enrolled_or_reachable_gets_no_invitation() {
    let invited = Invited::new().await;
    invited
        .world
        .sql("UPDATE candidates SET phone_enrolled_at = now() - interval '13 months'")
        .await;
    assert_eq!(invited.resend().await, "none/no_channel");

    invited
        .world
        .sql("UPDATE candidates SET phone_enrolled_at = now()")
        .await;
    invited
        .world
        .sql("UPDATE messaging_channel_accounts SET templates = '{}'")
        .await;
    // Brazil lists no SMS.
    assert_eq!(invited.resend().await, "none/no_channel");
    assert!(invited.world.whatsapp.sends().is_empty());
}

#[tokio::test]
async fn an_invitation_is_checked_again_at_the_worker() {
    let lapsed = Invited::new().await;
    lapsed.resend().await;
    lapsed
        .world
        .sql("UPDATE candidates SET phone_enrolled_at = now() - interval '13 months'")
        .await;
    lapsed.deliver().await;
    assert_eq!(lapsed.stored().await, "none/no_channel");

    let disabled = Invited::new().await;
    disabled.resend().await;
    disabled
        .world
        .sql("UPDATE messaging_channel_accounts SET status = 'disabled'")
        .await;
    assert_eq!(disabled.deliver().await, delivery::Outcome::Failed);
    assert_eq!(disabled.stored().await, "whatsapp/failed");

    for world in [&lapsed.world, &disabled.world] {
        assert!(world.whatsapp.sends().is_empty());
    }
}

#[tokio::test]
async fn an_sms_invitation_goes_where_the_pack_lists_sms() {
    let invited = Invited::new().await;
    invited
        .world
        .sql("UPDATE jobs SET location_country_code = 'US'")
        .await;
    invited.world.account("sms").await;
    assert_eq!(invited.resend().await, "sms/pending");

    invited.deliver().await;

    let sends = invited.world.sms.sends();
    let RecordedBody::Text(text) = &sends[0].body else {
        panic!("SMS takes text");
    };
    assert!(text.contains("/schedule/open#token="), "{text}");
    assert!(invited.world.whatsapp.sends().is_empty());
}

#[tokio::test]
async fn an_erased_candidate_gets_no_message() {
    let booked = Booked::on_whatsapp().await;
    let candidate = CandidateId::from_uuid(booked.link.candidate);
    let (id, _) = booked
        .remind_after(super::reminders::erase(&booked.world, candidate.as_uuid()))
        .await;
    assert_eq!(booked.row(id).await, "skipped/candidate_erased");
    assert!(booked.world.whatsapp.sends().is_empty());
    booked.message(SchedulingMessage::Confirmation).await;
    assert!(booked.world.whatsapp.sends().is_empty());
}

/// Makes the writes `event` of `table` fail: only the first one, or every one. A sequence is not
/// rolled back, so the second try of the first write finds it already used.
async fn break_writes(world: &World, event: &str, table: &str, only_first: bool) {
    let condition = if only_first {
        "nextval('broken_writes') = 1"
    } else {
        "true"
    };
    world
        .sql("CREATE SEQUENCE IF NOT EXISTS broken_writes")
        .await;
    world
        .sql("GRANT USAGE ON SEQUENCE broken_writes TO PUBLIC")
        .await;
    world
        .sql(&format!(
            "CREATE FUNCTION break_write() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 IF {condition} THEN RAISE EXCEPTION 'broken write'; END IF;
                 RETURN NEW;
             END $$"
        ))
        .await;
    world
        .sql(&format!(
            "CREATE TRIGGER broken BEFORE {event} ON {table}
             FOR EACH ROW EXECUTE FUNCTION break_write()"
        ))
        .await;
}

#[tokio::test]
async fn a_record_that_fails_once_after_an_accepted_reminder_is_written_again() {
    for (event, table) in [
        ("INSERT", "audit_logs"),
        ("UPDATE OF sent_at", "scheduled_event_reminders"),
    ] {
        let booked = Booked::on_whatsapp().await;
        break_writes(&booked.world, event, table, true).await;

        let (id, outcome) = booked.remind().await;

        assert_eq!(outcome, reminders::Outcome::Done, "{table}");
        assert_eq!(booked.row(id).await, "sent/-", "{table}");
        assert_eq!(booked.world.whatsapp.sends().len(), 1, "{table}");
    }
}

#[tokio::test]
async fn a_record_that_fails_once_after_a_confirmation_or_invitation_is_written_again() {
    let booked = Booked::on_whatsapp().await;
    booked.drop_email().await;
    booked.written().await;
    break_writes(&booked.world, "INSERT", "audit_logs", true).await;
    booked.message(SchedulingMessage::Confirmation).await;
    assert_eq!(
        booked
            .world
            .value("SELECT confirmation_delivery FROM scheduled_events")
            .await,
        "sent"
    );
    assert_eq!(booked.world.whatsapp.sends().len(), 1);

    let invited = Invited::new().await;
    invited.resend().await;
    break_writes(&invited.world, "INSERT", "audit_logs", true).await;
    assert_eq!(invited.deliver().await, delivery::Outcome::Sent);
    assert_eq!(invited.stored().await, "whatsapp/sent");
    assert_eq!(invited.world.whatsapp.sends().len(), 1);
}

#[tokio::test]
async fn an_accepted_cancellation_is_never_sent_twice_when_its_record_fails() {
    for only_first in [true, false] {
        let booked = Booked::on_whatsapp().await;
        booked.drop_email().await;
        booked.written().await;
        booked.cancel_by_team().await;
        break_writes(&booked.world, "INSERT", "audit_logs", only_first).await;

        let outcome = booked.message(SchedulingMessage::CancelledByTeam).await;

        assert_eq!(outcome, messages::Outcome::Done);
        assert_eq!(booked.world.whatsapp.sends().len(), 1);
        assert_eq!(
            booked
                .world
                .value("SELECT candidate_notified FROM scheduled_events")
                .await,
            "true"
        );
        if only_first {
            assert!(booked.audit().await.contains("cancelled_by_team"));
        }
    }
}

#[tokio::test]
async fn a_cancellation_that_did_not_reach_the_phone_is_not_shown_as_told() {
    let booked = Booked::on_whatsapp().await;
    booked.drop_email().await;
    booked.written().await;
    booked.cancel_by_team().await;
    let notified = "SELECT candidate_notified FROM scheduled_events";
    booked.world.whatsapp.fail_next(5, SendFailure::Retryable);

    for _ in 0..5 {
        let outcome = booked.message(SchedulingMessage::CancelledByTeam).await;
        assert_eq!(outcome, messages::Outcome::Retry);
    }
    assert_eq!(booked.world.value(notified).await, "false");

    booked.message(SchedulingMessage::CancelledByTeam).await;
    assert_eq!(booked.world.value(notified).await, "true");
}

/// Counts the invitation jobs a write asked for.
#[derive(Default)]
struct CountedInvitations(Mutex<usize>);

impl SchedulingInvitationQueue for CountedInvitations {
    fn enqueue<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        _input: &'a SchedulingInvitationInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        *self.0.lock().unwrap() += 1;
        Box::pin(async { Ok(()) })
    }
}

/// `channel/delivery` of a link created for a candidate without an email, after `change` of
/// their phone, and the invitation jobs it asked for.
async fn created_after(change: impl AsyncFnOnce(&World, &Link)) -> (String, usize) {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let earlier = world.link(Who::One(ana.interviewer)).await;
    world.reachable(&earlier).await;
    world
        .sql(&format!(
            "UPDATE candidates SET email = NULL WHERE id = '{}'",
            earlier.candidate
        ))
        .await;
    change(&world, &earlier).await;
    let candidate = CandidateId::from_uuid(earlier.candidate);
    let application = insert_application(
        &world.pool,
        world.org,
        world.unit,
        candidate,
        world.owner,
        at(NOW),
    )
    .await;
    world
        .sql("UPDATE jobs SET location_country_code = 'BR'")
        .await;
    let queue = CountedInvitations::default();
    let messaging = world.messaging();
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let (link, _) = links::create(
        &mut tx,
        world.unit,
        ApplicationId::from_uuid(application.application_id),
        links::ValidLink {
            target: links::LinkTarget::Interviewer(ana.interviewer),
            title: "Interview".to_owned(),
            duration_minutes: 60,
            min_notice_minutes: 60,
            horizon_days: 14,
            expires_in_days: 7,
        },
        &writer(&world),
        &queue,
        Some(&messaging),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let stored = format!(
        "{}/{}",
        link.invitation_channel.as_str(),
        link.invitation_delivery.as_str()
    );
    let jobs = *queue.0.lock().unwrap();
    (stored, jobs)
}

#[tokio::test]
async fn a_new_link_reaches_an_enrolled_number_only_when_it_is_not_stopped() {
    assert_eq!(
        created_after(async |_, _| {}).await,
        ("whatsapp/pending".to_owned(), 1)
    );
    assert_eq!(
        created_after(async |world, _| world.stop(NUMBER).await).await,
        ("none/no_channel".to_owned(), 0)
    );
    let never_enrolled = created_after(async |world, _| {
        world
            .sql("UPDATE candidates SET phone_enrolled_at = NULL, phone_enrollment_seq = NULL")
            .await;
    })
    .await;
    assert_eq!(never_enrolled, ("none/no_channel".to_owned(), 0));
}

#[tokio::test]
async fn a_stopped_or_never_enrolled_number_gets_no_invitation_on_a_resend() {
    let stopped = Invited::new().await;
    stopped.world.stop(NUMBER).await;
    assert_eq!(stopped.resend().await, "none/no_channel");

    let never = Invited::new().await;
    never
        .world
        .sql("UPDATE candidates SET phone_enrolled_at = NULL, phone_enrollment_seq = NULL")
        .await;
    assert_eq!(never.resend().await, "none/no_channel");
}

#[tokio::test]
async fn a_us_job_confirms_and_tells_of_a_cancel_by_sms_text() {
    let booked = Booked::on_whatsapp().await;
    booked.drop_email().await;
    booked.written().await;
    booked
        .world
        .sql("UPDATE jobs SET location_country_code = 'US'")
        .await;
    booked.world.account("sms").await;

    booked.message(SchedulingMessage::Confirmation).await;
    booked.cancel_by_team().await;
    booked.message(SchedulingMessage::CancelledByTeam).await;

    let texts: Vec<String> = booked
        .world
        .sms
        .sends()
        .into_iter()
        .map(|send| match send.body {
            RecordedBody::Text(text) => text,
            RecordedBody::Template { .. } => panic!("SMS takes text"),
        })
        .collect();
    let [confirmation, cancellation] = texts.as_slice() else {
        panic!("two messages: {texts:?}");
    };
    assert!(confirmation.contains("https://meet.example.test/x"));
    assert!(cancellation.contains("Example job"), "{cancellation}");
    assert_ne!(confirmation, cancellation);
    assert!(!format!("{texts:?}").contains("/schedule/"));
    assert!(booked.world.whatsapp.sends().is_empty());
}

#[tokio::test]
async fn a_fallback_reminder_after_the_email_was_corrected_carries_no_link() {
    let world = World::new().await;
    let ana = world.interviewer("ana").await;
    let link = world.link(Who::One(ana.interviewer)).await;
    world.reachable(&link).await;
    let invited = Invited { world, link };
    assert_eq!(invited.deliver().await, delivery::Outcome::Sent);
    assert_eq!(invited.stored().await, "email/sent");
    let booked = Booked::book(invited.world, invited.link, &ana).await;
    let candidate = booked.link.candidate;
    booked
        .world
        .sql(&format!(
            "UPDATE candidates SET email = 'corrected@example.test' WHERE id = '{candidate}'"
        ))
        .await;
    booked
        .world
        .sql("UPDATE messaging_channel_accounts SET status = 'disabled'")
        .await;

    booked.remind().await;

    let mail = booked.mail.sent();
    let body = mail[0].email.text_body();
    assert!(body.contains("contact the"), "{body}");
    assert!(!body.contains("token="), "{body}");
}

#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn no_log_line_of_a_booking_or_a_delivery_holds_the_number_or_the_link() {
    // `tracing` caches for the whole process whether a log call is enabled: a global
    // subscriber that writes nowhere keeps every thread interested.
    static EVERY_THREAD: std::sync::Once = std::sync::Once::new();
    EVERY_THREAD.call_once(|| {
        let nowhere = tracing_subscriber::fmt()
            .with_writer(std::io::sink)
            .with_max_level(tracing::Level::TRACE)
            .finish();
        let _ = tracing::subscriber::set_global_default(nowhere);
    });
    let logs = CapturedLogs::default();
    let writer = logs.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .finish(),
    );

    let booked = Booked::on_whatsapp().await;
    booked.world.whatsapp.fail_next(1, SendFailure::Retryable);
    booked.remind().await;
    booked.remind().await;
    let reminders = sent(&booked.world);
    let audit = booked.audit().await;
    let invited = Invited::new().await;
    invited.resend().await;
    invited.deliver().await;
    let sends = sent(&invited.world);
    let link = sends[0].1[2].clone();
    let token = link.split("#token=").nth(1).expect("a booking link");

    let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(!logged.is_empty());
    let private = [NUMBER, &NUMBER[1..], token, "provider-token"];
    for secret in private
        .into_iter()
        .chain(reminders[0].1.iter().map(String::as_str))
    {
        assert!(!audit.contains(secret), "{secret:?} in the audit log");
        // The fixtures write the number into rows themselves, which sqlx logs.
        let line = logged
            .lines()
            .find(|line| line.contains(secret) && !line.contains("sqlx::query"));
        assert!(line.is_none(), "{line:?}");
    }
}
