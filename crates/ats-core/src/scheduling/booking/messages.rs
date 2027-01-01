//! `scheduling.confirmation`: the four interview messages of a candidate and the three calendar
//! notices to staff (interview scheduling spec §7.6, §7.10 and §7.11, ADR 0023 A6). The notices
//! and the candidate's own changes go by email; the confirmation and a team cancellation reach a
//! candidate without an email by WhatsApp or SMS, without the booking link.
//!
//! The confirmation is claimed on its event and its result is fenced. A change message
//! (`rescheduled`, `cancelled`, `cancelled_by_team`) has no column: an event is cancelled only
//! once, so its task's attempts and one idempotency key per event bound it. A notice is bounded
//! the same way, with one key per event and generation. Each message reads what it rests on
//! immediately before the send.

use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use sqlx::{PgPool, Row as _};
use uuid::Uuid;

use super::delivery::fill;
use super::link::SchedulingLinkKey;
use super::messaging::{self, Messaging, Notice, Route, Text};
use super::{
    CalendarSync, CalendarSyncOperation, CalendarSyncReason, ConfirmationDelivery,
    InvitationDelivery, ScheduledEventCancelReason, ScheduledEventStatus, notices,
};
use crate::ai::Clock;
use crate::country_packs::{CountryCode, NoticeLocale};
use crate::db::DbError;
use crate::email::{EmailError, EmailSender, IdempotencyKey, Mailbox, OutboundEmail};
use crate::ids::{
    BusinessUnitId, CandidateId, JobId, OrganizationId, ScheduledEventId, SchedulingLinkId, UserId,
};
use crate::jobs::JobLanguage;
use crate::messaging::SendFailure;
use crate::messaging::delivery::record_send;
use crate::offers::letter::format_date;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::queue::{SchedulingMessage, SchedulingMessageInput};
use crate::repo::{self, from_micros, micros, tenant_sql};
use crate::scheduling::tz;
use crate::tenancy::{TenantScope, TenantTx};

pub(super) const MAX_ATTEMPTS: i32 = 5;
pub(super) const CLAIM: SignedDuration = SignedDuration::from_secs(45);
pub(super) const SEND_DEADLINE: Duration = Duration::from_secs(15);

const SUBJECT: &str = "\
SELECT business_unit_id, candidate_id FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND id = $2";

const LOCK_EVENT: &str = "\
SELECT e.job_id, e.interviewer_user_id, e.status, e.cancel_reason, e.calendar_sync,
    e.sync_operation, e.video_url, e.candidate_time_zone, e.confirmation_delivery,
    e.confirmation_attempts, e.confirmation_claim_token,
    (extract(epoch FROM e.confirmation_claimed_until) * 1000000)::bigint AS claimed_until,
    (extract(epoch FROM e.starts_at) * 1000000)::bigint AS starts_at, l.title,
    e.calendar_sync_reason, e.sync_generation, e.interviewer_time_zone, l.application_id,
    CASE WHEN l.created_by ->> 'kind' = 'user'
        THEN (l.created_by ->> 'id')::uuid END AS creator,
    CASE WHEN l.status = 'open'
        THEN (extract(epoch FROM l.expires_at) * 1000000)::bigint END AS link_open_until,
    l.id AS link_id, l.invitation_delivery, l.sent_to_digest
FROM scheduled_events e
JOIN scheduling_links l ON l.organization_id = e.organization_id AND l.id = e.link_id
WHERE /*tenant*/e.organization_id = $1 AND e.id = $2
FOR UPDATE OF e";

const CLAIM_CONFIRMATION: &str = "\
UPDATE scheduled_events
SET confirmation_delivery = 'sending', confirmation_claim_token = $3,
    confirmation_claimed_until = to_timestamp($4::float8 / 1000000),
    confirmation_attempts = confirmation_attempts + 1
WHERE /*tenant*/organization_id = $1 AND id = $2";

const END_CONFIRMATION: &str = "\
UPDATE scheduled_events
SET confirmation_delivery = $3, confirmation_channel = $4, confirmation_claim_token = NULL,
    confirmation_claimed_until = NULL
WHERE /*tenant*/organization_id = $1 AND id = $2";

/// What a message needs besides the database.
#[derive(Clone)]
pub struct Settings {
    pub sender: Arc<dyn EmailSender>,
    /// The origin of the message IDs.
    pub public_origin: String,
    /// Tells whether a link was sent to the candidate's current address.
    pub link_key: SchedulingLinkKey,
    pub clock: Arc<dyn Clock>,
    pub lock_timeout: Duration,
    /// `None` where no messaging is configured: then only email goes.
    pub messaging: Option<Messaging>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing is left for this task.
    Done,
    /// Try again later.
    Retry,
}

struct Event {
    unit: BusinessUnitId,
    candidate: CandidateId,
    job: JobId,
    interviewer: UserId,
    status: ScheduledEventStatus,
    cancel_reason: Option<ScheduledEventCancelReason>,
    /// The create of the event has ended, with or without success.
    written: bool,
    video_url: Option<String>,
    time_zone: Option<String>,
    delivery: ConfirmationDelivery,
    attempts: i32,
    claim_token: Option<Uuid>,
    claimed_until: Option<Timestamp>,
    starts_at: Timestamp,
    title: Option<String>,
    /// The end of the event's current sync, as a notice reports it.
    notice: Option<SchedulingMessage>,
    generation: i32,
    interviewer_time_zone: String,
    application: Uuid,
    /// The user who created the link.
    creator: Option<UserId>,
    /// The end of the link while it is `open`; it may have passed.
    link_open_until: Option<Timestamp>,
    link: SchedulingLinkId,
    invitation: InvitationDelivery,
    sent_to_digest: Option<Vec<u8>>,
    /// `None` for an erased candidate and for one without an email.
    email: Option<String>,
    /// `None` for an erased candidate and for one without a phone.
    phone: Option<String>,
    erased: bool,
    locale: NoticeLocale,
}

fn unreadable(what: &'static str) -> DbError {
    DbError::from(sqlx::Error::Decode(what.into()))
}

/// The candidate `FOR SHARE`, then the event.
async fn lock(tx: &mut TenantTx, id: ScheduledEventId) -> Result<Option<Event>, DbError> {
    let organization_id = tx.organization_id();
    let subject: Option<(Uuid, Uuid)> = sqlx::query_as(&tenant_sql(SUBJECT))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some((unit, candidate_id)) = subject else {
        return Ok(None);
    };
    let unit = BusinessUnitId::from_uuid(unit);
    let candidate_id = CandidateId::from_uuid(candidate_id);
    let candidate = repo::candidates::get_for_share(tx, unit, candidate_id)
        .await?
        .ok_or_else(|| unreadable("candidate of an event"))?;
    let row = sqlx::query(&tenant_sql(LOCK_EVENT))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    let status: String = row.try_get("status")?;
    let reason: Option<String> = row.try_get("cancel_reason")?;
    let sync: String = row.try_get("calendar_sync")?;
    let operation: String = row.try_get("sync_operation")?;
    let delivery: String = row.try_get("confirmation_delivery")?;
    let claimed_until: Option<i64> = row.try_get("claimed_until")?;
    let operation = CalendarSyncOperation::parse(&operation);
    let sync = CalendarSync::parse(&sync);
    let written = operation == Some(CalendarSyncOperation::Create)
        && matches!(sync, Some(CalendarSync::Synced | CalendarSync::Failed));
    let sync_reason: Option<String> = row.try_get("calendar_sync_reason")?;
    let notice = match sync {
        Some(CalendarSync::Failed) if operation == Some(CalendarSyncOperation::Purge) => {
            Some(SchedulingMessage::ManualCleanup)
        }
        Some(CalendarSync::Failed) => Some(SchedulingMessage::SyncFailed),
        Some(CalendarSync::Synced)
            if sync_reason.as_deref() == Some(CalendarSyncReason::Unverified.as_str()) =>
        {
            Some(SchedulingMessage::Unverified)
        }
        _ => None,
    };
    let invitation: String = row.try_get("invitation_delivery")?;
    let creator: Option<Uuid> = row.try_get("creator")?;
    let link_open_until: Option<i64> = row.try_get("link_open_until")?;
    Ok(Some(Event {
        unit,
        candidate: candidate_id,
        job: JobId::from_uuid(row.try_get("job_id")?),
        interviewer: UserId::from_uuid(row.try_get("interviewer_user_id")?),
        status: ScheduledEventStatus::parse(&status).ok_or_else(|| unreadable("event status"))?,
        cancel_reason: reason
            .as_deref()
            .and_then(ScheduledEventCancelReason::parse),
        written,
        video_url: row.try_get("video_url")?,
        time_zone: row.try_get("candidate_time_zone")?,
        delivery: ConfirmationDelivery::parse(&delivery)
            .ok_or_else(|| unreadable("confirmation delivery"))?,
        attempts: row.try_get("confirmation_attempts")?,
        claim_token: row.try_get("confirmation_claim_token")?,
        claimed_until: claimed_until.map(from_micros),
        starts_at: from_micros(row.try_get("starts_at")?),
        title: row.try_get("title")?,
        notice,
        generation: row.try_get("sync_generation")?,
        interviewer_time_zone: row.try_get("interviewer_time_zone")?,
        application: row.try_get("application_id")?,
        creator: creator.map(UserId::from_uuid),
        link_open_until: link_open_until.map(from_micros),
        link: SchedulingLinkId::from_uuid(row.try_get("link_id")?),
        invitation: InvitationDelivery::parse(&invitation)
            .ok_or_else(|| unreadable("invitation delivery"))?,
        sent_to_digest: row.try_get("sent_to_digest")?,
        email: (!candidate.is_anonymized())
            .then(|| candidate.email.clone())
            .flatten(),
        phone: (!candidate.is_anonymized())
            .then(|| candidate.phone.clone())
            .flatten(),
        erased: candidate.is_anonymized(),
        locale: candidate.locale,
    }))
}

/// Whether the candidate has the link's current version: staff shared it, or its last
/// invitation reached the address they have now. A resend ends the older version before it
/// delivers the next one.
fn holds_working_link(event: &Event, key: &SchedulingLinkKey) -> bool {
    match event.invitation {
        InvitationDelivery::Shared => true,
        InvitationDelivery::Sent => key.sent_to_email(
            event.link,
            event.email.as_deref(),
            event.sent_to_digest.as_deref(),
        ),
        _ => false,
    }
}

async fn end(
    tx: &mut TenantTx,
    id: ScheduledEventId,
    delivery: ConfirmationDelivery,
    channel: Option<&str>,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(END_CONFIRMATION))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(delivery.as_str())
        .bind(channel)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Sends the message of `input`, once at most per call.
pub async fn deliver(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingMessageInput,
) -> Result<Outcome, DbError> {
    match input.message {
        SchedulingMessage::Confirmation => confirmation(pool, settings, input).await,
        SchedulingMessage::Rescheduled
        | SchedulingMessage::Cancelled
        | SchedulingMessage::CancelledByTeam => change(pool, settings, input).await,
        SchedulingMessage::SyncFailed
        | SchedulingMessage::ManualCleanup
        | SchedulingMessage::Unverified => notice(pool, settings, input).await,
    }
}

async fn begin(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingMessageInput,
) -> Result<TenantTx, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
    TenantTx::begin_guarded(pool, &scope, settings.lock_timeout).await
}

/// Whether there is still an interview ahead, and someone to tell.
fn confirmable(event: &Event, now: Timestamp) -> bool {
    event.status == ScheduledEventStatus::Confirmed && !event.erased && event.starts_at > now
}

/// How a message reaches the candidate (the delivery rule of spec §7.4).
#[derive(PartialEq, Eq)]
enum Way {
    Email(String),
    Message(Route),
}

impl Way {
    fn channel(&self) -> &'static str {
        match self {
            Self::Email(_) => "email",
            Self::Message(route) => route.kind.as_str(),
        }
    }
}

/// `None` when no channel reaches the candidate.
async fn way(
    tx: &mut TenantTx,
    settings: &Settings,
    event: &Event,
    notice: Notice,
) -> Result<Option<Way>, DbError> {
    if let Some(email) = &event.email {
        return Ok(Some(Way::Email(email.clone())));
    }
    if event.phone.is_none() {
        return Ok(None);
    }
    let country = job(tx, event).await?.content.location.country;
    let messaging = settings.messaging.as_ref();
    let phone = event.phone.as_deref();
    Ok(
        messaging::first_route(tx, messaging, country, phone, notice)
            .await?
            .map(Way::Message),
    )
}

async fn job(tx: &mut TenantTx, event: &Event) -> Result<repo::jobs::Job, DbError> {
    repo::jobs::get(tx, event.unit, event.job)
        .await?
        .ok_or_else(|| unreadable("job of an event"))
}

/// What goes to the provider.
enum Ready {
    Email(Box<OutboundEmail>),
    Message(Box<messaging::Prepared>),
}

/// The message by WhatsApp or SMS. It carries no booking link.
async fn prepare(
    tx: &mut TenantTx,
    settings: &Settings,
    event: &Event,
    route: &Route,
    text: Text,
) -> Result<Ready, DbError> {
    let configured = settings
        .messaging
        .as_ref()
        .ok_or_else(|| unreadable("messaging of a route"))?;
    let job = job(tx, event).await?;
    let start = start_local(event.starts_at, event.time_zone.as_deref(), event.locale);
    let message = messaging::message(
        route,
        text,
        job.content.location.country,
        event.locale,
        &messaging::Values {
            job_title: &job.content.title,
            start_local: &start,
            video_link: event.video_url.as_deref(),
            ..messaging::Values::default()
        },
    );
    Ok(Ready::Message(Box::new(
        messaging::prepare(tx, configured, route, message).await?,
    )))
}

async fn confirmation(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingMessageInput,
) -> Result<Outcome, DbError> {
    let id = ScheduledEventId::from_uuid(input.event_id);
    let mut tx = begin(pool, settings, input).await?;
    let Some(event) = lock(&mut tx, id).await? else {
        return Ok(Outcome::Done);
    };
    let now = settings.clock.now();
    match event.delivery {
        ConfirmationDelivery::Pending => {}
        ConfirmationDelivery::Sending if event.claimed_until.is_some_and(|until| until > now) => {
            return Ok(Outcome::Retry);
        }
        // A claim that expired with no result: a crash or a timeout left it.
        ConfirmationDelivery::Sending => {}
        _ => return Ok(Outcome::Done),
    }
    let way = if confirmable(&event, now) {
        if !event.written {
            return Ok(Outcome::Done);
        }
        way(&mut tx, settings, &event, Notice::Confirmation).await?
    } else {
        None
    };
    let Some(way) = way else {
        end(&mut tx, id, ConfirmationDelivery::Skipped, None).await?;
        tx.commit().await?;
        return Ok(Outcome::Done);
    };
    let email = match &way {
        Way::Email(_) => {
            let key = format!("scheduling-confirmation.{}", input.event_id);
            compose(&mut tx, &event, input.message, &key, None).await?
        }
        Way::Message(_) => None,
    };
    // An address the sender would refuse never becomes sendable.
    let unsendable = matches!(way, Way::Email(_)) && email.is_none();
    if event.attempts >= MAX_ATTEMPTS || unsendable {
        end(&mut tx, id, ConfirmationDelivery::Failed, None).await?;
        tx.commit().await?;
        return Ok(Outcome::Done);
    }
    let token = Uuid::new_v4();
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(CLAIM_CONFIRMATION))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(token)
        .bind(micros(now + CLAIM))
        .execute(tx.conn())
        .await?;
    tx.commit().await?;

    // The last check, immediately before the send.
    let mut tx = begin(pool, settings, input).await?;
    let Some(current) = lock(&mut tx, id).await? else {
        return Ok(Outcome::Done);
    };
    if current.claim_token != Some(token) {
        return Ok(Outcome::Done);
    }
    if !confirmable(&current, settings.clock.now()) {
        end(&mut tx, id, ConfirmationDelivery::Skipped, None).await?;
        tx.commit().await?;
        return Ok(Outcome::Done);
    }
    let still = self::way(&mut tx, settings, &current, Notice::Confirmation).await?;
    if still.as_ref() != Some(&way) {
        // Composed for what no longer holds: the next attempt composes anew.
        end(&mut tx, id, ConfirmationDelivery::Pending, None).await?;
        tx.commit().await?;
        return Ok(Outcome::Retry);
    }
    let ready = match (&way, email) {
        (Way::Email(_), Some(email)) => Ready::Email(Box::new(email)),
        (Way::Message(route), _) => {
            prepare(&mut tx, settings, &current, route, Text::Confirmation).await?
        }
        (Way::Email(_), None) => return Err(unreadable("email of a confirmation")),
    };
    tx.commit().await?;

    let sent = send(settings, ready).await;
    let (delivery, outcome) = match &sent {
        Ok(()) => (ConfirmationDelivery::Sent, Outcome::Done),
        Err(Failure::Retry) if event.attempts + 1 < MAX_ATTEMPTS => {
            (ConfirmationDelivery::Pending, Outcome::Retry)
        }
        Err(_) => (ConfirmationDelivery::Failed, Outcome::Done),
    };
    // The audit row of a send is written first, so it holds even when the fenced write does not.
    if sent.is_ok() {
        record_send(true, || async {
            audit(pool, settings, input, &event, way.channel()).await
        })
        .await?;
    }
    stopped(pool, settings, input, &event, &way, &sent).await?;
    record_send(sent.is_ok(), || async {
        let mut tx = begin(pool, settings, input).await?;
        if lock(&mut tx, id)
            .await?
            .is_some_and(|current| current.claim_token == Some(token))
        {
            let channel = (delivery == ConfirmationDelivery::Sent).then_some(way.channel());
            end(&mut tx, id, delivery, channel).await?;
        }
        tx.commit().await
    })
    .await?;
    Ok(outcome)
}

/// Records the stop a provider reported.
async fn stopped(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingMessageInput,
    event: &Event,
    way: &Way,
    sent: &Result<(), Failure>,
) -> Result<(), DbError> {
    if let (Err(Failure::Stopped), Way::Message(route), Some(configured)) =
        (sent, way, &settings.messaging)
    {
        let mut tx = begin(pool, settings, input).await?;
        let now = settings.clock.now();
        messaging::suppress(&mut tx, configured, event.unit, route, now).await?;
        tx.commit().await?;
    }
    Ok(())
}

/// A change message of a cancelled event.
async fn change(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingMessageInput,
) -> Result<Outcome, DbError> {
    let cancelled_for = match input.message {
        SchedulingMessage::Rescheduled => ScheduledEventCancelReason::Rescheduled,
        SchedulingMessage::Cancelled => ScheduledEventCancelReason::Candidate,
        SchedulingMessage::CancelledByTeam => ScheduledEventCancelReason::Staff,
        SchedulingMessage::Confirmation
        | SchedulingMessage::SyncFailed
        | SchedulingMessage::ManualCleanup
        | SchedulingMessage::Unverified => return Ok(Outcome::Done),
    };
    let id = ScheduledEventId::from_uuid(input.event_id);
    let mut tx = begin(pool, settings, input).await?;
    let Some(event) = lock(&mut tx, id).await? else {
        return Ok(Outcome::Done);
    };
    if event.cancel_reason != Some(cancelled_for) || event.erased {
        return Ok(Outcome::Done);
    }
    let way = if input.message == SchedulingMessage::CancelledByTeam {
        way(&mut tx, settings, &event, Notice::Cancelled).await?
    } else {
        // The candidate made the change on the page, which shows it (spec §7.11).
        event.email.clone().map(Way::Email)
    };
    let Some(way) = way else {
        if input.message == SchedulingMessage::CancelledByTeam {
            repo::booking::set_notified(&mut tx, event.unit, id, false).await?;
            tx.commit().await?;
        }
        return Ok(Outcome::Done);
    };
    let key = format!("scheduling-change.{}", input.event_id);
    // A staff cancel may leave the link open: the email says so to a candidate who holds it.
    // Read under the candidate's lock, which every write of a link takes; the link itself is not
    // in the email, because it is never stored.
    let open_until = event.link_open_until.filter(|until| {
        input.message == SchedulingMessage::CancelledByTeam
            && *until > settings.clock.now()
            && holds_working_link(&event, &settings.link_key)
    });
    let ready = match &way {
        Way::Email(_) => compose(&mut tx, &event, input.message, &key, open_until)
            .await?
            .map(|email| Ready::Email(Box::new(email))),
        Way::Message(route) => {
            Some(prepare(&mut tx, settings, &event, route, Text::Cancelled).await?)
        }
    };
    tx.commit().await?;
    let Some(ready) = ready else {
        return Ok(Outcome::Done);
    };
    let sent = send(settings, ready).await;
    stopped(pool, settings, input, &event, &way, &sent).await?;
    let by_message = matches!(way, Way::Message(_));
    if sent.is_ok() {
        let audited = record_send(true, || async {
            audit(pool, settings, input, &event, way.channel()).await
        })
        .await;
        if !by_message {
            // A repeat sends nothing twice: the email has its idempotency key.
            audited?;
            return Ok(Outcome::Done);
        }
        let told = record_send(true, || async {
            notified(pool, settings, input, &event, true).await
        })
        .await;
        // A message has no idempotency key, so this task never runs again once it was accepted.
        if let Err(error) = audited.and(told) {
            tracing::error!(%error, event_id = %input.event_id, "a sent cancellation is not recorded");
        }
        return Ok(Outcome::Done);
    }
    // Staff see that nobody has told the candidate, however the task ends.
    if by_message {
        notified(pool, settings, input, &event, false).await?;
    }
    match sent {
        Err(Failure::Retry) => Ok(Outcome::Retry),
        _ => Ok(Outcome::Done),
    }
}

/// Records whether a message told the candidate of a cancellation.
async fn notified(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingMessageInput,
    event: &Event,
    told: bool,
) -> Result<(), DbError> {
    let mut tx = begin(pool, settings, input).await?;
    let id = ScheduledEventId::from_uuid(input.event_id);
    repo::booking::set_notified(&mut tx, event.unit, id, told).await?;
    tx.commit().await
}

/// Why a send did not go.
enum Failure {
    Retry,
    Final,
    /// The provider reported a stop.
    Stopped,
}

/// A notice to staff, sent only while the event is still in the state it reports: a reconnect
/// may have queued it again.
async fn notice(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingMessageInput,
) -> Result<Outcome, DbError> {
    let id = ScheduledEventId::from_uuid(input.event_id);
    let mut tx = begin(pool, settings, input).await?;
    let Some(event) = lock(&mut tx, id).await? else {
        return Ok(Outcome::Done);
    };
    if event.notice != Some(input.message) {
        return Ok(Outcome::Done);
    }
    let recipient = match input.message {
        SchedulingMessage::SyncFailed => event.creator,
        _ => Some(event.interviewer),
    };
    let address = match recipient {
        Some(user) => repo::users::get(&mut tx, user)
            .await?
            .map(|user| user.email),
        None => None,
    };
    tx.commit().await?;
    let (Some(address), Some((subject, body))) = (
        address,
        notices::text(
            input.message,
            id,
            event.application,
            event.starts_at,
            &event.interviewer_time_zone,
        ),
    ) else {
        return Ok(Outcome::Done);
    };
    let key = IdempotencyKey::new(&format!(
        "scheduling-notice.{}.{}",
        input.event_id, event.generation
    ));
    let Some(message) = Mailbox::new(&address)
        .and_then(|mailbox| OutboundEmail::new(vec![mailbox], subject, body, key?))
        .ok()
    else {
        return Ok(Outcome::Done);
    };
    Ok(
        match send(settings, Ready::Email(Box::new(message))).await {
            Err(Failure::Retry) => Outcome::Retry,
            _ => Outcome::Done,
        },
    )
}

fn email_failure(error: EmailError) -> Failure {
    match error {
        EmailError::Rejected {
            permanent: true, ..
        }
        | EmailError::InvalidAddress => Failure::Final,
        _ => Failure::Retry,
    }
}

async fn send(settings: &Settings, ready: Ready) -> Result<(), Failure> {
    match ready {
        Ready::Email(message) => {
            tokio::time::timeout(SEND_DEADLINE, settings.sender.send(*message))
                .await
                .unwrap_or(Err(EmailError::Unavailable))
                .map(|_| ())
                .map_err(email_failure)
        }
        Ready::Message(prepared) => {
            messaging::send(&prepared, SEND_DEADLINE)
                .await
                .map_err(|failure| match failure {
                    SendFailure::Retryable => Failure::Retry,
                    SendFailure::Permanent { .. } => Failure::Final,
                    SendFailure::OptedOut => Failure::Stopped,
                })
        }
    }
}

async fn audit(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingMessageInput,
    event: &Event,
    channel: &'static str,
) -> Result<(), DbError> {
    let mut tx = begin(pool, settings, input).await?;
    let entry = NewAuditEntry {
        business_unit_id: Some(event.unit),
        actor: Actor::System,
        subject: Subject::Candidate(event.candidate),
        event: AuditEvent::SchedulingConfirmationSent {
            event_id: ScheduledEventId::from_uuid(input.event_id),
            channel,
            message: name(input.message),
        },
        trace_id: None,
        occurred_at: settings.clock.now(),
    };
    repo::audit_logs::append(&mut tx, &entry).await?;
    tx.commit().await
}

fn name(message: SchedulingMessage) -> &'static str {
    match message {
        SchedulingMessage::Confirmation => "confirmation",
        SchedulingMessage::Rescheduled => "rescheduled",
        SchedulingMessage::Cancelled => "cancelled",
        SchedulingMessage::CancelledByTeam => "cancelled_by_team",
        SchedulingMessage::SyncFailed => "sync_failed",
        SchedulingMessage::ManualCleanup => "manual_cleanup",
        SchedulingMessage::Unverified => "unverified",
    }
}

macro_rules! texts {
    ($pack:literal, $name:literal) => {
        [
            include_str!(concat!(
                "../../country_packs/",
                $pack,
                "/scheduling/",
                $name,
                ".en-US.txt"
            )),
            include_str!(concat!(
                "../../country_packs/",
                $pack,
                "/scheduling/",
                $name,
                ".pt-BR.txt"
            )),
        ]
    };
}

macro_rules! pack {
    ($pack:literal) => {
        Pack {
            confirmation: texts!($pack, "confirmation"),
            rescheduled: texts!($pack, "rescheduled"),
            cancelled: texts!($pack, "cancelled"),
            cancelled_by_team: texts!($pack, "cancelled_by_team"),
            cancelled_by_team_open: texts!($pack, "cancelled_by_team_open"),
            meeting_link_pending: texts!($pack, "meeting_link_pending"),
        }
    };
}

/// Each text in `en-US` and in `pt-BR`.
struct Pack {
    confirmation: [&'static str; 2],
    rescheduled: [&'static str; 2],
    cancelled: [&'static str; 2],
    cancelled_by_team: [&'static str; 2],
    /// The same, while the candidate can book again.
    cancelled_by_team_open: [&'static str; 2],
    meeting_link_pending: [&'static str; 2],
}

const GENERIC: Pack = pack!("generic");
const BR: Pack = pack!("br");
const US: Pack = pack!("us");

/// Monday first.
const WEEKDAYS_PT_BR: &str =
    include_str!("../../country_packs/generic/scheduling/weekdays.pt-BR.txt");

/// The start in the candidate's zone with the zone's name, in the message's language.
pub(super) fn start_local(
    starts_at: Timestamp,
    time_zone: Option<&str>,
    locale: NoticeLocale,
) -> String {
    let zone = time_zone.and_then(|name| tz::zone(name).ok());
    let (local, name) = zone.map_or_else(
        || (jiff::tz::Offset::UTC.to_datetime(starts_at), "UTC"),
        |zone| (zone.wall_clock(starts_at), zone.name()),
    );
    match locale {
        NoticeLocale::EnUs => format!(
            "{}, {}, {} ({name})",
            local.strftime("%A"),
            format_date(local.date(), JobLanguage::EnUs),
            local.strftime("%-I:%M %p"),
        ),
        NoticeLocale::PtBr => {
            let weekday = usize::try_from(local.date().weekday().to_monday_zero_offset())
                .ok()
                .and_then(|day| WEEKDAYS_PT_BR.lines().nth(day))
                .unwrap_or_default();
            format!(
                "{weekday}, {}, {} ({name})",
                format_date(local.date(), JobLanguage::PtBr),
                local.strftime("%H:%M"),
            )
        }
    }
}

struct Values<'a> {
    organization_name: &'a str,
    job_title: &'a str,
    interview_title: &'a str,
    interviewer_name: &'a str,
    start_local: &'a str,
    video_link: Option<&'a str>,
    /// Set while a cancelled interview's link still books.
    open_until: Option<&'a str>,
}

/// The subject and body from the pack of the job's country, in the candidate's language.
fn render(
    message: SchedulingMessage,
    country: CountryCode,
    locale: NoticeLocale,
    values: &Values<'_>,
) -> Option<(String, String)> {
    let pack = match country.as_str() {
        "BR" => BR,
        "US" => US,
        _ => GENERIC,
    };
    let language = match locale {
        NoticeLocale::EnUs => 0,
        NoticeLocale::PtBr => 1,
    };
    let texts = match message {
        SchedulingMessage::Confirmation => pack.confirmation,
        SchedulingMessage::Rescheduled => pack.rescheduled,
        SchedulingMessage::Cancelled => pack.cancelled,
        SchedulingMessage::CancelledByTeam if values.open_until.is_some() => {
            pack.cancelled_by_team_open
        }
        SchedulingMessage::CancelledByTeam => pack.cancelled_by_team,
        SchedulingMessage::SyncFailed
        | SchedulingMessage::ManualCleanup
        | SchedulingMessage::Unverified => return None,
    };
    let video_link = values
        .video_link
        .unwrap_or_else(|| pack.meeting_link_pending[language].trim());
    let values = [
        ("{organization_name}", values.organization_name),
        ("{job_title}", values.job_title),
        ("{interview_title}", values.interview_title),
        ("{interviewer_name}", values.interviewer_name),
        ("{start_local}", values.start_local),
        ("{video_link}", video_link),
        ("{open_until}", values.open_until.unwrap_or_default()),
    ];
    let template = texts[language];
    let (subject, body) = template.split_once("\n---\n").unwrap_or(("", template));
    Some((fill(subject.trim(), &values), fill(body, &values)))
}

async fn compose(
    tx: &mut TenantTx,
    event: &Event,
    message: SchedulingMessage,
    key: &str,
    open_until: Option<Timestamp>,
) -> Result<Option<OutboundEmail>, DbError> {
    let Some(address) = event.email.as_deref() else {
        return Ok(None);
    };
    let job = repo::jobs::get(tx, event.unit, event.job)
        .await?
        .ok_or_else(|| unreadable("job of an event"))?;
    let organization = repo::organizations::current(tx)
        .await?
        .ok_or_else(|| unreadable("organization"))?;
    let interviewer = repo::users::get(tx, event.interviewer)
        .await?
        .ok_or_else(|| unreadable("interviewer of an event"))?;
    let zone = event.time_zone.as_deref();
    let open_until = open_until.map(|until| start_local(until, zone, event.locale));
    let Some((subject, body)) = render(
        message,
        job.content.location.country,
        event.locale,
        &Values {
            organization_name: &organization.name,
            job_title: &job.content.title,
            interview_title: event.title.as_deref().unwrap_or_default(),
            interviewer_name: &interviewer.display_name,
            start_local: &start_local(event.starts_at, zone, event.locale),
            video_link: event.video_url.as_deref(),
            open_until: open_until.as_deref(),
        },
    ) else {
        return Ok(None);
    };
    let key = IdempotencyKey::new(key);
    Ok(Mailbox::new(address)
        .and_then(|mailbox| OutboundEmail::new(vec![mailbox], subject, body, key?))
        .ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permanent_rejections_end_one_off_messages_for_either_cause() {
        use crate::email::RejectionCause;
        for cause in [RejectionCause::Recipient, RejectionCause::Other] {
            assert!(matches!(
                email_failure(EmailError::Rejected {
                    permanent: true,
                    cause
                }),
                Failure::Final
            ));
            assert!(matches!(
                email_failure(EmailError::Rejected {
                    permanent: false,
                    cause
                }),
                Failure::Retry
            ));
        }
    }

    #[test]
    fn every_message_text_has_a_subject_and_only_known_placeholders() {
        const ALLOWED: [&str; 7] = [
            "organization_name",
            "job_title",
            "interview_title",
            "interviewer_name",
            "start_local",
            "video_link",
            "open_until",
        ];
        for pack in [GENERIC, BR, US] {
            for template in [
                pack.confirmation,
                pack.rescheduled,
                pack.cancelled,
                pack.cancelled_by_team,
                pack.cancelled_by_team_open,
            ]
            .concat()
            {
                assert!(template.contains("\n---\n"));
                for part in template.split('{').skip(1) {
                    let name = part.split('}').next().unwrap_or_default();
                    assert!(ALLOWED.contains(&name), "{name}");
                }
            }
            assert!(pack.confirmation.iter().all(|t| t.contains("{video_link}")));
            assert!(
                pack.cancelled_by_team_open
                    .iter()
                    .all(|t| t.contains("{open_until}"))
            );
        }
    }

    #[test]
    fn the_start_is_written_in_the_candidates_zone_and_language() {
        let start = "2027-03-09T17:00:00Z".parse().unwrap();
        assert_eq!(
            start_local(start, Some("America/Sao_Paulo"), NoticeLocale::EnUs),
            "Tuesday, March 9, 2027, 2:00 PM (America/Sao_Paulo)"
        );
        assert_eq!(
            start_local(start, Some("America/Sao_Paulo"), NoticeLocale::PtBr),
            "terça-feira, 9 de março de 2027, 14:00 (America/Sao_Paulo)"
        );
    }
}
