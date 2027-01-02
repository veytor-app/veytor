//! The reminders of a confirmed interview, 24 hours and 1 hour before (interview scheduling spec
//! §5.7 and §7.8, ADR 0023 A4 and A6).
//!
//! The booking writes the four rows and enqueues each pending one for its `due_at`. A delivery
//! locks the candidate, the link, the event and the reminder, in that order, claims the row, reads
//! everything again immediately before the send, and writes its result only while the claim is
//! still its own. Every path, the sweep included, ends a row `skipped` with `too_late` once the
//! database clock reaches the start.
//!
//! A reminder by WhatsApp or SMS goes only to the number the candidate chose. When that number,
//! its stop list entry or the account no longer allows it, the reminder goes by email instead and
//! its row says why.

use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use sqlx::{PgPool, Row as _};
use subtle::ConstantTimeEq as _;
use uuid::Uuid;

use super::book::BookingSeam;
use super::delivery::{booking_url, fill};
use super::link::SchedulingLinkKey;
use super::messages::{CLAIM, MAX_ATTEMPTS, SEND_DEADLINE, start_local};
use super::messaging::{self, Messaging, Route, Text, Unusable};
use super::{
    ReminderChannel, ReminderOffset, ReminderOutcome, ReminderRecipient, ReminderStatus,
    ScheduledEventStatus,
};
use crate::country_packs::{CountryCode, NoticeLocale};
use crate::db::DbError;
use crate::email::{EmailError, EmailSender, IdempotencyKey, Mailbox, OutboundEmail};
use crate::ids::{
    BusinessUnitId, CandidateId, JobId, OrganizationId, ScheduledEventId, SchedulingLinkId, UserId,
};
use crate::messaging::delivery::record_send;
use crate::messaging::{ChannelKind, SendFailure};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::queue::{SchedulingReminderInput, SchedulingReminderQueue};
use crate::repo::{self, from_micros, micros, record_query, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

const INSERT: &str = "\
INSERT INTO scheduled_event_reminders (id, organization_id, business_unit_id, event_id,
    recipient, offset_kind, channel, due_at, status, outcome_code)
VALUES ($1, $2, $3, $4, $5, $6, $7, to_timestamp($8::float8 / 1000000), $9, $10)";

/// The rows a reminder hangs from, read without a lock: these columns never change.
const SUBJECT: &str = "\
SELECT e.id, e.business_unit_id, e.candidate_id, e.link_id
FROM scheduled_event_reminders r
JOIN scheduled_events e ON e.organization_id = r.organization_id AND e.id = r.event_id
WHERE /*tenant*/r.organization_id = $1 AND r.id = $2";

const LOCK_LINK: &str = "\
SELECT title, link_version, sent_to_digest FROM scheduling_links
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR SHARE";

const LOCK_EVENT: &str = "\
SELECT job_id, interviewer_user_id, status, video_url, candidate_time_zone,
    interviewer_time_zone, reminder_destination, (extract(epoch FROM starts_at) * 1000000)::bigint AS starts_at
FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR SHARE";

const LOCK_REMINDER: &str = "\
SELECT recipient, offset_kind, channel, status, attempts, claim_token,
    (extract(epoch FROM claimed_until) * 1000000)::bigint AS claimed_until
FROM scheduled_event_reminders
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR UPDATE";

const CLAIM_REMINDER: &str = "\
UPDATE scheduled_event_reminders
SET status = 'sending', claim_token = $3, claimed_until = to_timestamp($4::float8 / 1000000),
    attempts = attempts + 1
WHERE /*tenant*/organization_id = $1 AND id = $2";

const END: &str = "\
UPDATE scheduled_event_reminders
SET status = $3, outcome_code = $4, claim_token = NULL, claimed_until = NULL,
    sent_at = to_timestamp($5::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2";

/// Organization IDs only; each organization is then swept in its own scope.
const ORGANIZATIONS: &str = "\
SELECT DISTINCT organization_id FROM scheduled_event_reminders
WHERE status IN ('pending', 'sending')
ORDER BY organization_id";

/// Due for 15 minutes, with no task that can still run it. A delayed task counts as one.
const LOST: &str = "\
SELECT r.id FROM scheduled_event_reminders r
WHERE /*tenant*/r.organization_id = $1
  AND (r.status = 'pending'
       OR (r.status = 'sending' AND r.claimed_until <= $2::text::timestamptz))
  AND GREATEST(r.due_at, r.claimed_until) <= $2::text::timestamptz - INTERVAL '15 minutes'
  AND NOT EXISTS (SELECT 1 FROM underway.task t
      WHERE t.task_queue_name = 'scheduling.reminder'
        AND t.input -> 'step_input' ->> 'organization_id' = $1::uuid::text
        AND t.input -> 'step_input' ->> 'reminder_id' = r.id::text
        AND (t.state = 'pending' OR (t.state = 'in_progress'
             AND t.last_heartbeat_at IS NOT NULL
             AND (t.last_heartbeat_at + t.heartbeat > clock_timestamp()
                  OR (SELECT count(*) FROM underway.task_attempt a
                      WHERE a.task_queue_name = t.task_queue_name AND a.task_id = t.id)
                      < (t.retry_policy).max_attempts))))
ORDER BY r.id";

/// The booked interview the four rows are written for.
pub(crate) struct Booked {
    pub unit: BusinessUnitId,
    pub event: ScheduledEventId,
    pub starts_at: Timestamp,
    /// What the candidate chose.
    pub channel: ReminderChannel,
    /// The clock reading of the booking.
    pub at: Timestamp,
}

/// One row to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Planned {
    pub recipient: ReminderRecipient,
    pub offset: ReminderOffset,
    pub channel: ReminderChannel,
    pub due_at: Timestamp,
    /// Why the row is written `skipped`; `None` for a pending one.
    pub skipped: Option<ReminderOutcome>,
}

fn before_start(offset: ReminderOffset) -> SignedDuration {
    match offset {
        ReminderOffset::Day => SignedDuration::from_hours(24),
        ReminderOffset::Hour => SignedDuration::from_hours(1),
    }
}

/// The four reminders of an interview booked at `at` (spec §7.8): the candidate's two on
/// `channel` and the interviewer's two by email.
pub fn plan(starts_at: Timestamp, channel: ReminderChannel, at: Timestamp) -> [Planned; 4] {
    let row = |recipient, offset| {
        let channel = match recipient {
            ReminderRecipient::Candidate => channel,
            ReminderRecipient::Interviewer => ReminderChannel::Email,
        };
        let due_at = starts_at - before_start(offset);
        let skipped = if channel == ReminderChannel::None {
            Some(ReminderOutcome::NoChannel)
        } else {
            (due_at <= at).then_some(ReminderOutcome::TooLate)
        };
        Planned {
            recipient,
            offset,
            channel,
            due_at,
            skipped,
        }
    };
    [
        row(ReminderRecipient::Candidate, ReminderOffset::Day),
        row(ReminderRecipient::Candidate, ReminderOffset::Hour),
        row(ReminderRecipient::Interviewer, ReminderOffset::Day),
        row(ReminderRecipient::Interviewer, ReminderOffset::Hour),
    ]
}

/// Writes the reminders of `booked` in the booking's transaction and enqueues the pending ones.
pub(crate) async fn write(
    tx: &mut TenantTx,
    queue: &dyn SchedulingReminderQueue,
    booked: &Booked,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    for planned in plan(booked.starts_at, booked.channel, booked.at) {
        let id = Uuid::new_v4();
        let status = if planned.skipped.is_some() {
            ReminderStatus::Skipped
        } else {
            ReminderStatus::Pending
        };
        record_query(INSERT);
        sqlx::query(INSERT)
            .bind(id)
            .bind(organization_id.as_uuid())
            .bind(booked.unit.as_uuid())
            .bind(booked.event.as_uuid())
            .bind(planned.recipient.as_str())
            .bind(planned.offset.as_str())
            .bind(planned.channel.as_str())
            .bind(micros(planned.due_at))
            .bind(status.as_str())
            .bind(planned.skipped.map(ReminderOutcome::as_str))
            .execute(tx.conn())
            .await?;
        if planned.skipped.is_none() {
            let input = SchedulingReminderInput {
                organization_id: organization_id.as_uuid(),
                reminder_id: id,
            };
            let delay =
                Duration::try_from(planned.due_at.duration_since(booked.at)).unwrap_or_default();
            queue.enqueue_after(tx.conn(), &input, delay).await?;
        }
    }
    Ok(())
}

/// What a delivery needs besides the database.
#[derive(Clone)]
pub struct Settings {
    pub sender: Arc<dyn EmailSender>,
    /// The origin of the links and of the message IDs.
    pub public_origin: String,
    pub link_key: SchedulingLinkKey,
    /// Reads the database clock, except in tests.
    pub seam: Arc<dyn BookingSeam>,
    pub lock_timeout: Duration,
    /// `None` where no messaging is configured: then a messaging reminder goes by email.
    pub messaging: Option<Messaging>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing is left for this task.
    Done,
    /// Try again later.
    Retry,
}

/// What the message rests on, read under the locks.
struct State {
    unit: BusinessUnitId,
    candidate: CandidateId,
    candidate_name: Option<String>,
    erased: bool,
    email: Option<String>,
    phone: Option<String>,
    /// The digest of the number a messaging reminder was chosen for.
    destination: Option<Vec<u8>>,
    locale: NoticeLocale,
    link: SchedulingLinkId,
    link_version: i32,
    sent_to_digest: Option<Vec<u8>>,
    title: Option<String>,
    event: ScheduledEventId,
    event_status: ScheduledEventStatus,
    starts_at: Timestamp,
    job: JobId,
    /// Where the interviewer's reminder goes; `None` once they lost their access.
    interviewer_email: Option<String>,
    interviewer_name: String,
    candidate_time_zone: Option<String>,
    interviewer_time_zone: String,
    video_url: Option<String>,
    recipient: ReminderRecipient,
    offset: ReminderOffset,
    channel: ReminderChannel,
    status: ReminderStatus,
    attempts: i32,
    claim_token: Option<Uuid>,
    claimed_until: Option<Timestamp>,
    /// The clock, read after the last lock.
    now: Timestamp,
}

impl State {
    /// Why the reminder can no longer be sent, and how its row ends.
    fn refusal(&self) -> Option<(ReminderStatus, ReminderOutcome)> {
        let skipped = |outcome| Some((ReminderStatus::Skipped, outcome));
        if self.event_status != ScheduledEventStatus::Confirmed {
            return skipped(ReminderOutcome::EventCancelled);
        }
        if self.erased {
            return skipped(ReminderOutcome::CandidateErased);
        }
        if self.now >= self.starts_at {
            return skipped(ReminderOutcome::TooLate);
        }
        match self.recipient {
            // A messaging reminder needs an email only when it falls back to it.
            ReminderRecipient::Candidate
                if self.channel == ReminderChannel::Email && self.email.is_none() =>
            {
                skipped(ReminderOutcome::NoAddress)
            }
            ReminderRecipient::Interviewer if self.interviewer_email.is_none() => {
                Some((ReminderStatus::Failed, ReminderOutcome::AccessRevoked))
            }
            _ => None,
        }
    }

    /// Whether the booking link was last sent to the candidate's current address (spec §7.8).
    fn link_is_bound(&self, key: &SchedulingLinkKey) -> bool {
        key.sent_to_email(
            self.link,
            self.email.as_deref(),
            self.sent_to_digest.as_deref(),
        )
    }

    /// What the composed message depends on and may change before the send.
    fn basis<'a>(&'a self, key: &SchedulingLinkKey) -> (Option<&'a str>, i32, bool) {
        match self.recipient {
            ReminderRecipient::Candidate => (
                self.email.as_deref(),
                self.link_version,
                self.link_is_bound(key),
            ),
            ReminderRecipient::Interviewer => (self.interviewer_email.as_deref(), 0, false),
        }
    }
}

fn unreadable(what: &'static str) -> DbError {
    DbError::from(sqlx::Error::Decode(what.into()))
}

/// The candidate, the link, the event, then the reminder.
async fn lock(tx: &mut TenantTx, settings: &Settings, id: Uuid) -> Result<Option<State>, DbError> {
    let organization_id = tx.organization_id().as_uuid();
    let subject: Option<(Uuid, Uuid, Uuid, Uuid)> = sqlx::query_as(&tenant_sql(SUBJECT))
        .bind(organization_id)
        .bind(id)
        .fetch_optional(tx.conn())
        .await?;
    let Some((event_id, unit, candidate_id, link_id)) = subject else {
        return Ok(None);
    };
    let unit = BusinessUnitId::from_uuid(unit);
    let candidate_id = CandidateId::from_uuid(candidate_id);
    let candidate = repo::candidates::get_for_share(tx, unit, candidate_id)
        .await?
        .ok_or_else(|| unreadable("candidate of a reminder"))?;
    let link = sqlx::query(&tenant_sql(LOCK_LINK))
        .bind(organization_id)
        .bind(link_id)
        .fetch_one(tx.conn())
        .await?;
    let event = sqlx::query(&tenant_sql(LOCK_EVENT))
        .bind(organization_id)
        .bind(event_id)
        .fetch_one(tx.conn())
        .await?;
    let reminder = sqlx::query(&tenant_sql(LOCK_REMINDER))
        .bind(organization_id)
        .bind(id)
        .fetch_one(tx.conn())
        .await?;

    let interviewer = UserId::from_uuid(event.try_get("interviewer_user_id")?);
    let access = repo::scheduling::interviewers(tx, unit, &[interviewer])
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| unreadable("interviewer of a reminder"))?;
    let interviewer_email = if access.has_access {
        repo::users::get(tx, interviewer)
            .await?
            .map(|user| user.email)
    } else {
        None
    };
    let now = settings.seam.read_clock(tx.conn()).await?;

    let event_status: String = event.try_get("status")?;
    let recipient: String = reminder.try_get("recipient")?;
    let offset: String = reminder.try_get("offset_kind")?;
    let channel: String = reminder.try_get("channel")?;
    let status: String = reminder.try_get("status")?;
    let claimed_until: Option<i64> = reminder.try_get("claimed_until")?;
    Ok(Some(State {
        unit,
        candidate: candidate_id,
        erased: candidate.is_anonymized(),
        candidate_name: candidate.full_name.clone(),
        email: candidate.email.clone(),
        phone: candidate.phone.clone(),
        destination: event.try_get("reminder_destination")?,
        locale: candidate.locale,
        link: SchedulingLinkId::from_uuid(link_id),
        link_version: link.try_get("link_version")?,
        sent_to_digest: link.try_get("sent_to_digest")?,
        title: link.try_get("title")?,
        event: ScheduledEventId::from_uuid(event_id),
        event_status: ScheduledEventStatus::parse(&event_status)
            .ok_or_else(|| unreadable("event status"))?,
        starts_at: from_micros(event.try_get("starts_at")?),
        job: JobId::from_uuid(event.try_get("job_id")?),
        interviewer_email,
        interviewer_name: access.display_name,
        candidate_time_zone: event.try_get("candidate_time_zone")?,
        interviewer_time_zone: event.try_get("interviewer_time_zone")?,
        video_url: event.try_get("video_url")?,
        recipient: ReminderRecipient::parse(&recipient)
            .ok_or_else(|| unreadable("reminder recipient"))?,
        offset: ReminderOffset::parse(&offset).ok_or_else(|| unreadable("reminder offset"))?,
        channel: ReminderChannel::parse(&channel).ok_or_else(|| unreadable("reminder channel"))?,
        status: ReminderStatus::parse(&status).ok_or_else(|| unreadable("reminder status"))?,
        attempts: reminder.try_get("attempts")?,
        claim_token: reminder.try_get("claim_token")?,
        claimed_until: claimed_until.map(from_micros),
        now,
    }))
}

async fn end(
    tx: &mut TenantTx,
    id: Uuid,
    status: ReminderStatus,
    outcome: Option<ReminderOutcome>,
    sent_at: Option<Timestamp>,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(END))
        .bind(organization_id.as_uuid())
        .bind(id)
        .bind(status.as_str())
        .bind(outcome.map(ReminderOutcome::as_str))
        .bind(sent_at.map(micros))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// How this attempt reaches its recipient.
#[derive(PartialEq, Eq)]
enum Way {
    /// By email, with why when the candidate chose a message.
    Email(Option<ReminderOutcome>),
    Message(Route),
}

impl Way {
    fn channel(&self) -> &'static str {
        match self {
            Self::Email(_) => ReminderChannel::Email.as_str(),
            Self::Message(route) => route.kind.as_str(),
        }
    }

    fn fallback(&self) -> Option<ReminderOutcome> {
        match self {
            Self::Email(fallback) => *fallback,
            Self::Message(_) => None,
        }
    }
}

/// The way the reminder goes now (spec §7.8). A messaging reminder never goes to a number the
/// candidate did not choose.
async fn way(tx: &mut TenantTx, settings: &Settings, state: &State) -> Result<Way, DbError> {
    let kind = match state.channel {
        ReminderChannel::Whatsapp => ChannelKind::Whatsapp,
        ReminderChannel::Sms => ChannelKind::Sms,
        ReminderChannel::Email | ReminderChannel::None => return Ok(Way::Email(None)),
    };
    let country = job(tx, state).await?.content.location.country;
    let chosen = messaging::number(state.phone.as_deref(), country).is_some_and(|number| {
        let digest = settings.link_key.reminder_destination(state.event, &number);
        state
            .destination
            .as_deref()
            .is_some_and(|stored| digest.ct_eq(stored).into())
    });
    if !chosen {
        return Ok(Way::Email(Some(
            ReminderOutcome::DestinationChangedFallbackEmail,
        )));
    }
    let unavailable = Way::Email(Some(ReminderOutcome::ChannelUnavailableFallbackEmail));
    let Some(configured) = &settings.messaging else {
        return Ok(unavailable);
    };
    let phone = state.phone.as_deref();
    let notice = Some(messaging::Notice::Reminder);
    Ok(
        match messaging::route(tx, configured, country, phone, kind, notice).await? {
            Ok(route) => Way::Message(route),
            Err(Unusable::Suppressed) => Way::Email(Some(ReminderOutcome::SuppressedFallbackEmail)),
            Err(Unusable::Unavailable | Unusable::NoNumber) => unavailable,
        },
    )
}

async fn job(tx: &mut TenantTx, state: &State) -> Result<repo::jobs::Job, DbError> {
    repo::jobs::get(tx, state.unit, state.job)
        .await?
        .ok_or_else(|| unreadable("job of a reminder"))
}

/// What goes to the provider.
enum Ready {
    Email(Box<OutboundEmail>),
    Message(Box<messaging::Prepared>),
}

/// Why a send did not go.
enum Failure {
    /// Try again.
    Retry,
    /// It will never go.
    Final,
    /// The provider reported a stop.
    Stopped,
}

async fn send(settings: &Settings, ready: Ready) -> Result<(), Failure> {
    match ready {
        Ready::Email(message) => {
            tokio::time::timeout(SEND_DEADLINE, settings.sender.send(*message))
                .await
                .unwrap_or(Err(EmailError::Unavailable))
                .map(|_| ())
                .map_err(|error| match error {
                    EmailError::Rejected {
                        permanent: true, ..
                    }
                    | EmailError::InvalidAddress => Failure::Final,
                    _ => Failure::Retry,
                })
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

async fn begin(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingReminderInput,
) -> Result<TenantTx, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
    TenantTx::begin_guarded(pool, &scope, settings.lock_timeout).await
}

/// Sends the reminder of `input`, once at most per call.
pub async fn deliver(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingReminderInput,
) -> Result<Outcome, DbError> {
    deliver_after_claim(pool, settings, input, std::future::ready(())).await
}

/// [`deliver`], with `after_claim` awaited once the claim has committed and before the last
/// check: the point where a test makes another write commit.
pub async fn deliver_after_claim(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingReminderInput,
    after_claim: impl Future<Output = ()>,
) -> Result<Outcome, DbError> {
    let id = input.reminder_id;
    let mut tx = begin(pool, settings, input).await?;
    let Some(state) = lock(&mut tx, settings, id).await? else {
        return Ok(Outcome::Done);
    };
    match state.status {
        ReminderStatus::Pending => {}
        ReminderStatus::Sending if state.claimed_until.is_some_and(|until| until > state.now) => {
            return Ok(Outcome::Retry);
        }
        // A claim that expired with no result: a crash or a timeout left it.
        ReminderStatus::Sending => {}
        _ => return Ok(Outcome::Done),
    }
    let planned = match state.refusal() {
        Some(refused) => Err(refused),
        None if state.attempts >= MAX_ATTEMPTS => {
            Err((ReminderStatus::Failed, ReminderOutcome::SendFailed))
        }
        None => {
            let way = way(&mut tx, settings, &state).await?;
            match &way {
                Way::Email(Some(_)) if state.email.is_none() => {
                    Err((ReminderStatus::Skipped, ReminderOutcome::NoAddress))
                }
                // An address the sender would refuse never becomes sendable.
                Way::Email(_) => compose(&mut tx, settings, &state, id)
                    .await?
                    .map(|email| (way, Some(email)))
                    .ok_or((ReminderStatus::Failed, ReminderOutcome::SendFailed)),
                Way::Message(_) => Ok((way, None)),
            }
        }
    };
    let (chosen, email) = match planned {
        Ok(planned) => planned,
        Err((status, outcome)) => {
            end(&mut tx, id, status, Some(outcome), None).await?;
            tx.commit().await?;
            return Ok(Outcome::Done);
        }
    };
    let token = Uuid::new_v4();
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(CLAIM_REMINDER))
        .bind(organization_id.as_uuid())
        .bind(id)
        .bind(token)
        .bind(micros(state.now + CLAIM))
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    after_claim.await;

    // The last check, immediately before the send.
    let mut tx = begin(pool, settings, input).await?;
    let Some(current) = lock(&mut tx, settings, id).await? else {
        return Ok(Outcome::Done);
    };
    if current.claim_token != Some(token) {
        return Ok(Outcome::Done);
    }
    if let Some((status, outcome)) = current.refusal() {
        end(&mut tx, id, status, Some(outcome), None).await?;
        tx.commit().await?;
        return Ok(Outcome::Done);
    }
    if current.basis(&settings.link_key) != state.basis(&settings.link_key)
        || way(&mut tx, settings, &current).await? != chosen
    {
        // Composed for what no longer holds: the next attempt composes anew.
        end(&mut tx, id, ReminderStatus::Pending, None, None).await?;
        tx.commit().await?;
        return Ok(Outcome::Retry);
    }
    let ready = match (&chosen, email, &settings.messaging) {
        (Way::Email(_), Some(email), _) => Ready::Email(Box::new(email)),
        (Way::Message(route), _, Some(configured)) => Ready::Message(Box::new(
            prepare(&mut tx, configured, &current, route).await?,
        )),
        _ => return Err(unreadable("way of a reminder")),
    };
    tx.commit().await?;

    let sent = send(settings, ready).await;
    let (status, failure, outcome) = match &sent {
        Ok(()) => (ReminderStatus::Sent, chosen.fallback(), Outcome::Done),
        Err(Failure::Retry | Failure::Stopped) if state.attempts + 1 < MAX_ATTEMPTS => {
            (ReminderStatus::Pending, None, Outcome::Retry)
        }
        Err(_) => (
            ReminderStatus::Failed,
            Some(ReminderOutcome::SendFailed),
            Outcome::Done,
        ),
    };
    // The audit row of a send is written first, so it holds even when the fenced write does not.
    if sent.is_ok() {
        record_send(true, || async {
            audit(pool, settings, input, &state, &chosen).await
        })
        .await?;
    }
    // A stop holds even when this claim is lost; the next attempt then goes by email.
    if matches!(sent, Err(Failure::Stopped))
        && let (Way::Message(route), Some(configured)) = (&chosen, &settings.messaging)
    {
        let mut tx = begin(pool, settings, input).await?;
        let now = settings.seam.read_clock(tx.conn()).await?;
        messaging::suppress(&mut tx, configured, state.unit, route, now).await?;
        tx.commit().await?;
    }
    record_send(sent.is_ok(), || async {
        let mut tx = begin(pool, settings, input).await?;
        if let Some(current) = lock(&mut tx, settings, id)
            .await?
            .filter(|current| current.claim_token == Some(token))
        {
            let sent_at = sent.is_ok().then_some(current.now);
            end(&mut tx, id, status, failure, sent_at).await?;
        }
        tx.commit().await
    })
    .await?;
    Ok(outcome)
}

/// The message of a reminder by WhatsApp or SMS. It carries no booking link.
async fn prepare(
    tx: &mut TenantTx,
    configured: &Messaging,
    state: &State,
    route: &Route,
) -> Result<messaging::Prepared, DbError> {
    let job = job(tx, state).await?;
    let start = start_local(
        state.starts_at,
        state.candidate_time_zone.as_deref(),
        state.locale,
    );
    let text = match state.offset {
        ReminderOffset::Day => Text::ReminderDay,
        ReminderOffset::Hour => Text::ReminderHour,
    };
    let message = messaging::message(
        route,
        text,
        job.content.location.country,
        state.locale,
        &messaging::Values {
            job_title: &job.content.title,
            start_local: &start,
            video_link: state.video_url.as_deref(),
            ..messaging::Values::default()
        },
    );
    messaging::prepare(tx, configured, route, message).await
}

async fn audit(
    pool: &PgPool,
    settings: &Settings,
    input: SchedulingReminderInput,
    state: &State,
    way: &Way,
) -> Result<(), DbError> {
    let mut tx = begin(pool, settings, input).await?;
    let occurred_at = settings.seam.read_clock(tx.conn()).await?;
    let entry = NewAuditEntry {
        business_unit_id: Some(state.unit),
        actor: Actor::System,
        subject: Subject::Candidate(state.candidate),
        event: AuditEvent::SchedulingReminderSent {
            event_id: state.event,
            reminder_id: input.reminder_id,
            channel: way.channel(),
            outcome: way.fallback().map_or("sent", ReminderOutcome::as_str),
        },
        trace_id: None,
        occurred_at,
    };
    repo::audit_logs::append(&mut tx, &entry).await?;
    tx.commit().await
}

/// The interviewer's reminder is a fixed `en-US` email (spec §7.8).
fn interviewer_text(state: &State, job_title: &str) -> (String, String) {
    let ahead = match state.offset {
        ReminderOffset::Day => "24 hours",
        ReminderOffset::Hour => "1 hour",
    };
    let candidate = state.candidate_name.as_deref().unwrap_or("a candidate");
    let start = start_local(
        state.starts_at,
        Some(&state.interviewer_time_zone),
        NoticeLocale::EnUs,
    );
    let video = state
        .video_url
        .as_deref()
        .unwrap_or("The meeting link is not ready yet. Check your calendar.");
    (
        format!("Interview in {ahead}: {candidate}, {job_title}"),
        format!(
            "Hello,\n\nThis is a reminder of your interview with {candidate} for {job_title}.\n\n\
             When: {start}\nVideo link: {video}\n"
        ),
    )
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
            day: texts!($pack, "reminder_24h"),
            hour: texts!($pack, "reminder_1h"),
            contact_team: texts!($pack, "reminder_contact_team"),
            meeting_link_pending: texts!($pack, "meeting_link_pending"),
        }
    };
}

/// Each text in `en-US` and in `pt-BR`.
#[derive(Clone, Copy)]
struct Pack {
    day: [&'static str; 2],
    hour: [&'static str; 2],
    contact_team: [&'static str; 2],
    meeting_link_pending: [&'static str; 2],
}

const GENERIC: Pack = pack!("generic");
const BR: Pack = pack!("br");
const US: Pack = pack!("us");

struct Values<'a> {
    organization_name: &'a str,
    job_title: &'a str,
    interview_title: &'a str,
    interviewer_name: &'a str,
    start_local: &'a str,
    video_link: Option<&'a str>,
    /// `None` when the link was not sent to this address: the text then carries no token.
    link: Option<&'a str>,
}

/// The candidate's subject and body from the pack of the job's country, in their language.
fn render(
    offset: ReminderOffset,
    country: CountryCode,
    locale: NoticeLocale,
    values: &Values<'_>,
) -> (String, String) {
    let pack = match country.as_str() {
        "BR" => BR,
        "US" => US,
        _ => GENERIC,
    };
    let language = match locale {
        NoticeLocale::EnUs => 0,
        NoticeLocale::PtBr => 1,
    };
    let template = match offset {
        ReminderOffset::Day => pack.day,
        ReminderOffset::Hour => pack.hour,
    }[language];
    let video_link = values
        .video_link
        .unwrap_or_else(|| pack.meeting_link_pending[language].trim());
    let contact = fill(
        pack.contact_team[language].trim(),
        &[("{organization_name}", values.organization_name)],
    );
    let values = [
        ("{organization_name}", values.organization_name),
        ("{job_title}", values.job_title),
        ("{interview_title}", values.interview_title),
        ("{interviewer_name}", values.interviewer_name),
        ("{start_local}", values.start_local),
        ("{video_link}", video_link),
        ("{link}", values.link.unwrap_or(&contact)),
    ];
    let (subject, body) = template.split_once("\n---\n").unwrap_or(("", template));
    (fill(subject.trim(), &values), fill(body, &values))
}

/// The message of the reminder. It may hold the booking link: never log it.
async fn compose(
    tx: &mut TenantTx,
    settings: &Settings,
    state: &State,
    id: Uuid,
) -> Result<Option<OutboundEmail>, DbError> {
    let job = job(tx, state).await?;
    let (address, (subject, body)) = match state.recipient {
        ReminderRecipient::Interviewer => (
            state.interviewer_email.as_deref(),
            interviewer_text(state, &job.content.title),
        ),
        ReminderRecipient::Candidate => {
            let organization = repo::organizations::current(tx)
                .await?
                .ok_or_else(|| unreadable("organization"))?;
            let link = state.link_is_bound(&settings.link_key).then(|| {
                booking_url(
                    &settings.public_origin,
                    &settings.link_key,
                    state.link,
                    state.link_version,
                )
            });
            let start = start_local(
                state.starts_at,
                state.candidate_time_zone.as_deref(),
                state.locale,
            );
            let text = render(
                state.offset,
                job.content.location.country,
                state.locale,
                &Values {
                    organization_name: &organization.name,
                    job_title: &job.content.title,
                    interview_title: state.title.as_deref().unwrap_or_default(),
                    interviewer_name: &state.interviewer_name,
                    start_local: &start,
                    video_link: state.video_url.as_deref(),
                    link: link.as_deref(),
                },
            );
            (state.email.as_deref(), text)
        }
    };
    let Some(address) = address else {
        return Ok(None);
    };
    let key = IdempotencyKey::new(&format!("scheduling-reminder.{id}"));
    Ok(Mailbox::new(address)
        .and_then(|mailbox| OutboundEmail::new(vec![mailbox], subject, body, key?))
        .ok())
}

/// Enqueues again each reminder that is due and whose task is lost, one organization at a time.
/// The delivery then decides, `too_late` included.
pub async fn sweep(
    pool: &PgPool,
    queue: &dyn SchedulingReminderQueue,
    now: Timestamp,
    lock_timeout: Duration,
) -> Result<(), DbError> {
    let mut system = SystemTx::begin(pool).await?;
    record_query(ORGANIZATIONS);
    let organizations: Vec<Uuid> = sqlx::query_scalar(ORGANIZATIONS)
        .fetch_all(system.conn())
        .await?;
    system.commit().await?;
    let mut failed = false;
    for organization_id in organizations {
        let swept = async {
            let scope = TenantScope::new(OrganizationId::from_uuid(organization_id));
            let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
            let lost: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(LOST))
                .bind(organization_id)
                .bind(now.to_string())
                .fetch_all(tx.conn())
                .await?;
            for reminder_id in lost {
                let input = SchedulingReminderInput {
                    organization_id,
                    reminder_id,
                };
                queue
                    .enqueue_after(tx.conn(), &input, Duration::ZERO)
                    .await?;
            }
            tx.commit().await
        };
        if swept.await.is_err() {
            failed = true;
        }
    }
    if failed {
        return Err(DbError::Query("scheduling sweep incomplete".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reminder_text_uses_only_known_placeholders() {
        const ALLOWED: [&str; 7] = [
            "organization_name",
            "job_title",
            "interview_title",
            "interviewer_name",
            "start_local",
            "video_link",
            "link",
        ];
        for pack in [GENERIC, BR, US] {
            for template in [pack.day, pack.hour].concat() {
                assert!(template.contains("\n---\n"));
                assert!(template.contains("{link}") && template.contains("{video_link}"));
                for part in template.split('{').skip(1) {
                    let name = part.split('}').next().unwrap_or_default();
                    assert!(ALLOWED.contains(&name), "{name}");
                }
            }
            for sentence in pack.contact_team {
                assert!(!sentence.contains("{link}"), "{sentence}");
            }
        }
    }
}
