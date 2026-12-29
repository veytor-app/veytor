//! The end of a booking: a reschedule or a cancel by the candidate, and a cancel by the team
//! (interview scheduling spec §7.5 and §7.6). Every case locks the candidate, then the link, and
//! ends the event through [`end_confirmed_event`].

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;

use super::access::SchedulingContext;
use super::end::end_confirmed_event;
use super::messaging::{self, Messaging, Notice};
use super::{ScheduledEventCancelReason, ScheduledEventStatus, SchedulingLinkStatus};
use crate::db::DbError;
use crate::ids::{
    ApplicationId, BusinessUnitId, CandidateId, JobId, ScheduledEventId, SchedulingLinkId,
};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::queue::{
    CalendarSyncQueue, SchedulingMessage, SchedulingMessageInput, SchedulingMessageQueue,
};
use crate::repo::booking::EventRow;
use crate::repo::{self, tenant_sql};
use crate::scheduling::pools::Writer;
use crate::tenancy::{TenantScope, TenantTx};

/// The reschedules a link allows (spec P9).
pub const RESCHEDULES: i16 = 3;
/// A booked link works until this long after its interview ends.
const READ_AFTER_END: SignedDuration = SignedDuration::from_hours(24);
/// A link that opens again works for at least this long (spec §5.5).
const REOPENED_FOR: SignedDuration = SignedDuration::from_hours(7 * 24);

/// The jobs the end of an interview queues, each in the writer's transaction.
#[derive(Clone, Copy)]
pub struct Queues<'a> {
    pub sync: &'a dyn CalendarSyncQueue,
    pub messages: &'a dyn SchedulingMessageQueue,
    /// `None` where no messaging is configured: then only email reaches a candidate.
    pub messaging: Option<&'a Messaging>,
}

const JOB_OF_EVENT: &str = "\
SELECT job_id FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND id = $2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Reschedule,
    Cancel,
}

#[derive(Debug, thiserror::Error)]
pub enum ChangeError {
    #[error("the booking link does not work")]
    InvalidToken,
    /// The named booking is no longer the link's.
    #[error("the booking changed")]
    BookingChanged,
    /// The interview started, or the reschedules are used up.
    #[error("the booking can no longer be changed")]
    Closed,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// The candidate's reschedule or cancel of the booking `booking`.
pub async fn change_booking(
    pool: &PgPool,
    queues: Queues<'_>,
    context: &SchedulingContext,
    change: Change,
    booking: ScheduledEventId,
    trace_id: Option<TraceId>,
    lock_timeout: Duration,
) -> Result<(), ChangeError> {
    let scope = TenantScope::new(context.organization());
    let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
    let unit = context.unit();
    let link_id = context.link();

    let candidate_id = repo::booking::link_candidate(&mut tx, unit, link_id)
        .await?
        .ok_or(ChangeError::InvalidToken)?;
    let candidate = repo::candidates::get_for_share(&mut tx, unit, candidate_id)
        .await?
        .filter(|candidate| !candidate.is_anonymized())
        .ok_or(ChangeError::InvalidToken)?;
    // The credential again, under the locks: a change of the key, a resend, a share, a staff
    // cancel, or an erasure may have committed since the request was verified.
    let link = repo::booking::lock_link(&mut tx, unit, link_id)
        .await?
        .filter(|link| {
            link.candidate_id == candidate_id && link.link_version == context.link_version()
        })
        .ok_or(ChangeError::InvalidToken)?;
    let current = repo::booking::confirmed_event_of_link(&mut tx, unit, link_id).await?;
    let now = repo::booking::clock(tx.conn()).await?;
    let works = match link.status {
        SchedulingLinkStatus::Open => now < link.expires_at,
        SchedulingLinkStatus::Booked => current
            .as_ref()
            .is_some_and(|event| now <= event.ends_at + READ_AFTER_END),
        _ => false,
    };
    if !works {
        return Err(ChangeError::InvalidToken);
    }

    // With a newer booking, a reschedule of an older one is not a retry: it moves nothing.
    let open = current.is_none();
    let Some(event) = current.filter(|event| event.id == booking) else {
        let retry = change == Change::Reschedule
            && open
            && repo::booking::event_of_link(&mut tx, unit, link_id, booking)
                .await?
                .is_some_and(|event| {
                    event.cancel_reason == Some(ScheduledEventCancelReason::Rescheduled)
                });
        return if retry {
            Ok(())
        } else {
            Err(ChangeError::BookingChanged)
        };
    };
    let used_up = change == Change::Reschedule && link.reschedule_count >= RESCHEDULES;
    if now >= event.starts_at || used_up {
        return Err(ChangeError::Closed);
    }

    let (reason, message) = match change {
        Change::Reschedule => (
            ScheduledEventCancelReason::Rescheduled,
            SchedulingMessage::Rescheduled,
        ),
        Change::Cancel => (
            ScheduledEventCancelReason::Candidate,
            SchedulingMessage::Cancelled,
        ),
    };
    end_confirmed_event(&mut tx, queues.sync, unit, event.id, reason, now).await?;
    match change {
        Change::Reschedule => {
            repo::booking::reschedule_link(&mut tx, unit, link_id, now, now + REOPENED_FOR).await?;
        }
        Change::Cancel => {
            repo::booking::cancel_link(&mut tx, unit, link_id, "candidate", now).await?;
        }
    }
    // Without an email nothing is sent: the page shows the candidate their own change.
    if candidate.email.is_some() {
        send(&mut tx, queues.messages, event.id, message).await?;
    }
    let audit = match change {
        Change::Reschedule => AuditEvent::SchedulingRescheduled {
            event_id: event.id,
            link_id,
        },
        Change::Cancel => AuditEvent::SchedulingCancelled {
            event_id: event.id,
            by: "candidate",
        },
    };
    let writer = Writer {
        actor: Actor::Candidate(candidate_id),
        trace_id,
        now,
    };
    record(&mut tx, unit, &writer, candidate_id, audit).await?;
    tx.commit().await?;
    Ok(())
}

async fn send(
    tx: &mut TenantTx,
    queue: &dyn SchedulingMessageQueue,
    event: ScheduledEventId,
    message: SchedulingMessage,
) -> Result<(), DbError> {
    let input = SchedulingMessageInput {
        organization_id: tx.organization_id().as_uuid(),
        event_id: event.as_uuid(),
        message,
    };
    queue.enqueue(tx.conn(), &input).await
}

async fn record(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    writer: &Writer,
    candidate: CandidateId,
    event: AuditEvent,
) -> Result<(), DbError> {
    let entry = NewAuditEntry {
        business_unit_id: Some(unit),
        actor: writer.actor,
        subject: Subject::Candidate(candidate),
        event,
        trace_id: writer.trace_id.clone(),
        occurred_at: writer.now,
    };
    repo::audit_logs::append(tx, &entry).await?;
    Ok(())
}

/// Cancels `event` as the team does: the candidate is told by email, or staff see that nobody
/// told them. The caller holds the candidate and the link.
pub(super) async fn end_by_team(
    tx: &mut TenantTx,
    queues: Queues<'_>,
    unit: BusinessUnitId,
    candidate: &repo::candidates::Candidate,
    event: ScheduledEventId,
    writer: &Writer,
) -> Result<(), DbError> {
    let reason = ScheduledEventCancelReason::Staff;
    end_confirmed_event(tx, queues.sync, unit, event, reason, writer.now).await?;
    let told = !candidate.is_anonymized()
        && (candidate.email.is_some() || {
            let job_id: uuid::Uuid = sqlx::query_scalar(&tenant_sql(JOB_OF_EVENT))
                .bind(tx.organization_id().as_uuid())
                .bind(event.as_uuid())
                .fetch_one(tx.conn())
                .await?;
            let country = repo::jobs::get(tx, unit, JobId::from_uuid(job_id))
                .await?
                .ok_or_else(|| DbError::Query("an interview with no job".into()))?
                .content
                .location
                .country;
            let phone = candidate.phone.as_deref();
            messaging::first_route(tx, queues.messaging, country, phone, Notice::Cancelled)
                .await?
                .is_some()
        });
    if told {
        send(
            tx,
            queues.messages,
            event,
            SchedulingMessage::CancelledByTeam,
        )
        .await?;
    } else {
        repo::booking::set_notified(tx, unit, event, false).await?;
    }
    let audit = AuditEvent::SchedulingCancelled {
        event_id: event,
        by: "staff",
    };
    record(tx, unit, writer, candidate.id, audit).await
}

/// Whether a confirmed interview can still be cancelled: it has not started.
pub(super) fn can_cancel(event: &EventRow, now: Timestamp) -> bool {
    event.status == ScheduledEventStatus::Confirmed && now < event.starts_at
}

#[derive(Debug, thiserror::Error)]
pub enum CancelError {
    #[error("no such interview")]
    NotFound,
    #[error("the interview is cancelled or has started")]
    Closed,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// A staff cancel of one interview. With `reopen_link` the candidate may book again, which
/// counts no reschedule. Returns the interview's application.
pub async fn cancel_interview(
    tx: &mut TenantTx,
    queues: Queues<'_>,
    unit: BusinessUnitId,
    event: ScheduledEventId,
    reopen_link: bool,
    writer: &Writer,
) -> Result<ApplicationId, CancelError> {
    let (link_id, candidate_id, application): (SchedulingLinkId, CandidateId, ApplicationId) =
        repo::booking::event_owner(tx, unit, event)
            .await?
            .ok_or(CancelError::NotFound)?;
    let candidate = repo::candidates::get_for_share(tx, unit, candidate_id)
        .await?
        .ok_or(CancelError::NotFound)?;
    repo::booking::lock_link(tx, unit, link_id)
        .await?
        .ok_or(CancelError::NotFound)?;
    repo::booking::event_of_link(tx, unit, link_id, event)
        .await?
        .filter(|found| can_cancel(found, writer.now))
        .ok_or(CancelError::Closed)?;
    end_by_team(tx, queues, unit, &candidate, event, writer).await?;
    if reopen_link {
        let until = writer.now + REOPENED_FOR;
        repo::booking::reopen_link(tx, unit, link_id, writer.now, until).await?;
    } else {
        repo::booking::cancel_link(tx, unit, link_id, "staff", writer.now).await?;
    }
    Ok(application)
}
