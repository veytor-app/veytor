//! The booking transaction (interview scheduling spec §7.6 steps 2 to 4, ADR 0023 A4).
//!
//! One guarded transaction locks, in this order, the candidate, the link, the pool, the
//! interviewer locks by ascending key, and the connection rows. It reads the clock once, after
//! the last lock, and trusts nothing the caller read before it without checking it again.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use sqlx::{PgConnection, PgPool};

use super::access::SchedulingContext;
use super::link::SchedulingLinkKey;
use super::messaging::{self, Messaging, Unusable};
use super::allocation::{self, Contender};
use super::{ReminderChannel, SchedulingLinkStatus, reminders};
use crate::ai::BoxFuture;
use crate::country_packs::NoticeLocale;
use crate::db::DbError;
use crate::ids::{CalendarConnectionId, ScheduledEventId, UserId};
use crate::messaging::ChannelKind;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::queue::{CalendarSyncInput, CalendarSyncQueue, SchedulingReminderQueue};
use crate::repo;
use crate::repo::booking::{ConnectionRow, LockedLink, NewEvent};
use crate::scheduling::calendar::ProviderKind;
use crate::scheduling::lock::lock_interviewers;
use crate::scheduling::pools::Allocation;
use crate::scheduling::preferences::Preferences;
use crate::scheduling::tz;
use crate::tenancy::{TenantScope, TenantTx};

/// How far from the start the interviews are read that rules 3 and 4 of spec §6.2 and the
/// `least_busy` count can depend on.
const EVENTS_AROUND: SignedDuration = SignedDuration::from_hours(6 * 24);
const GRID_SECONDS: i64 = 15 * 60;

/// What step 1 read about one interviewer it kept (spec §7.6).
#[derive(Clone, PartialEq, Eq)]
pub struct EligibleInterviewer {
    pub interviewer: UserId,
    pub preferences_revision: i64,
    pub connection_id: CalendarConnectionId,
    pub provider: ProviderKind,
    pub provider_account_id: String,
    pub connection_revision: i64,
}

/// What the candidate chose, and the eligibility snapshot of step 1. No `Debug`: the snapshot
/// names provider accounts.
#[derive(Clone)]
pub struct BookingRequest {
    pub starts_at: Timestamp,
    /// The IANA name the candidate chose on the page.
    pub candidate_time_zone: String,
    pub reminder_channel: ReminderChannel,
    /// The page's `reminder_offer` of a messaging channel.
    pub reminder_offer: Option<String>,
    /// The interviewers free at `starts_at` when step 1 asked.
    pub snapshot: Vec<EligibleInterviewer>,
    pub trace_id: Option<TraceId>,
}

/// A committed booking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Booked {
    pub event_id: ScheduledEventId,
    pub interviewer: UserId,
}

/// Why nothing was booked. Every case leaves no write behind.
#[derive(Debug, thiserror::Error)]
pub enum BookingError {
    #[error("the booking link does not work")]
    InvalidToken,
    #[error("the link already has a booking")]
    LinkAlreadyBooked,
    #[error("the chosen time is no longer free")]
    SlotUnavailable,
    /// Off the grid, inside the notice period, past the horizon, or not in the future.
    #[error("the chosen time cannot be booked")]
    StartRefused,
    #[error("the time zone is not known")]
    TimeZoneUnknown,
    /// The destination the reminder choice was made for is gone.
    #[error("the reminder destination changed")]
    ReminderDestinationChanged,
    #[error("the reminder channel is not offered")]
    ReminderChannelRefused,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// The points at which a test steps into the transaction. Production uses [`DatabaseSeam`].
pub trait BookingSeam: Send + Sync {
    /// The one clock reading, taken after the last lock.
    fn read_clock<'a>(
        &'a self,
        connection: &'a mut PgConnection,
    ) -> BoxFuture<'a, Result<Timestamp, DbError>> {
        Box::pin(repo::booking::clock(connection))
    }

    fn after_candidate_lock(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    /// For the proof that the exclusion constraints hold without the advisory lock.
    #[cfg(feature = "test-support")]
    fn skips_interviewer_lock(&self) -> bool {
        false
    }
}

/// The database's `clock_timestamp()`.
#[derive(Debug, Clone, Copy, Default)]
pub struct DatabaseSeam;

impl BookingSeam for DatabaseSeam {}

/// What the transaction runs with.
#[derive(Clone, Copy)]
pub struct Booking<'a> {
    pub pool: &'a PgPool,
    pub queue: &'a dyn CalendarSyncQueue,
    pub reminders: &'a dyn SchedulingReminderQueue,
    pub seam: &'a dyn BookingSeam,
    /// `None` where no messaging is configured: then no messaging channel is offered.
    pub messaging: Option<&'a Messaging>,
    /// Verifies a `reminder_offer` and binds the reminders to the number.
    pub link_key: &'a SchedulingLinkKey,
    /// The wait for each lock, after which [`DbError::LockTimeout`].
    pub lock_timeout: Duration,
}

impl Booking<'_> {
    /// Books `request` on the one link of `context`, at the link's version the token named.
    pub async fn book(
        &self,
        context: &SchedulingContext,
        request: &BookingRequest,
    ) -> Result<Booked, BookingError> {
        let candidate_time_zone = tz::zone(&request.candidate_time_zone)
            .map_err(|_| BookingError::TimeZoneUnknown)?
            .name();
        let scope = TenantScope::new(context.organization());
        let mut tx = TenantTx::begin_guarded(self.pool, &scope, self.lock_timeout).await?;
        match self
            .locked(&mut tx, context, request, candidate_time_zone)
            .await
        {
            Ok(booked) => {
                tx.commit().await?;
                Ok(booked)
            }
            Err(refused) => {
                // The refusal is the answer, also when the rollback fails: the database then
                // ends the transaction itself.
                let _ = tx.rollback().await;
                Err(refused)
            }
        }
    }

    async fn locked(
        &self,
        tx: &mut TenantTx,
        context: &SchedulingContext,
        request: &BookingRequest,
        candidate_time_zone: &str,
    ) -> Result<Booked, BookingError> {
        let (unit, link_id) = (context.unit(), context.link());

        let candidate_id = repo::booking::link_candidate(tx, unit, link_id)
            .await?
            .ok_or(BookingError::InvalidToken)?;
        let candidate = repo::candidates::get_for_share(tx, unit, candidate_id)
            .await?
            .filter(|candidate| !candidate.is_anonymized())
            .ok_or(BookingError::InvalidToken)?;
        self.seam.after_candidate_lock().await;

        let link = repo::booking::lock_link(tx, unit, link_id)
            .await?
            .filter(|link| {
                link.candidate_id == candidate_id && link.link_version == context.link_version()
            })
            .ok_or(BookingError::InvalidToken)?;
        match link.status {
            SchedulingLinkStatus::Open => {}
            SchedulingLinkStatus::Booked => return Err(BookingError::LinkAlreadyBooked),
            _ => return Err(BookingError::InvalidToken),
        }

        // A single interviewer is a pool of one.
        let (allocation, members, cursor) = match (link.pool_id, link.interviewer_user_id) {
            (Some(pool_id), _) => {
                let pool = repo::scheduling::lock_pool(tx, unit, pool_id)
                    .await?
                    .ok_or(BookingError::SlotUnavailable)?;
                let members = repo::scheduling::pool_members(tx, unit, &[pool_id])
                    .await?
                    .into_iter()
                    .map(|(_, user)| user)
                    .collect();
                (pool.allocation, members, pool.round_robin_cursor)
            }
            (None, interviewer) => (
                Allocation::RoundRobin,
                interviewer.into_iter().collect::<Vec<_>>(),
                None,
            ),
        };

        let kept: Vec<UserId> = request
            .snapshot
            .iter()
            .map(|eligible| eligible.interviewer)
            .collect();
        if !self.skips_interviewer_lock() {
            lock_interviewers(tx, &kept).await?;
        }
        let connections = repo::booking::lock_connections(tx, &kept).await?;

        // The last lock is held: everything that depends on the time is decided with this.
        let now = self.seam.read_clock(tx.conn()).await?;
        if now >= link.expires_at {
            return Err(BookingError::InvalidToken);
        }
        let start = request.starts_at;
        check_start(start, now, &link)?;
        let number = self
            .check_reminder_choice(tx, context, request, &link, &candidate)
            .await?;

        let eligible =
            still_eligible(tx, context, &members, &request.snapshot, &connections).await?;
        let mut contenders = Vec::with_capacity(eligible.len());
        for (snapshot, preferences) in &eligible {
            // A stored value that this build cannot read drops its interviewer, not the pool.
            let (Ok(time_zone), Ok(buffer_minutes), Ok(daily_cap)) = (
                tz::zone(&preferences.values.time_zone),
                u16::try_from(preferences.values.buffer_minutes),
                u16::try_from(preferences.values.daily_cap),
            ) else {
                continue;
            };
            let booked = repo::booking::confirmed_events(
                tx,
                snapshot.interviewer,
                start - EVENTS_AROUND,
                start + EVENTS_AROUND,
            )
            .await?;
            contenders.push(Contender {
                interviewer: snapshot.interviewer,
                time_zone,
                buffer_minutes,
                daily_cap,
                booked,
            });
        }

        let chosen = allocation::choose(
            allocation,
            &members,
            cursor,
            start,
            link.duration_minutes,
            &contenders,
        )
        .ok_or(BookingError::SlotUnavailable)?;
        let (Some((chosen, _)), Some(contender)) = (
            eligible.iter().find(|(s, _)| s.interviewer == chosen),
            contenders.iter().find(|c| c.interviewer == chosen),
        ) else {
            return Err(BookingError::SlotUnavailable);
        };

        let event_id = ScheduledEventId::new();
        let ends_at = start + SignedDuration::from_mins(link.duration_minutes.into());
        let buffer = SignedDuration::from_mins(contender.buffer_minutes.into());
        let inserted = repo::booking::insert_event(
            tx,
            unit,
            &NewEvent {
                id: event_id,
                link_id,
                link: &link,
                interviewer: chosen.interviewer,
                connection_id: chosen.connection_id,
                provider: chosen.provider.as_str(),
                provider_account_id: &chosen.provider_account_id,
                starts_at: start,
                ends_at,
                blocked_until: ends_at + buffer,
                interviewer_time_zone: contender.time_zone.name(),
                candidate_time_zone,
                reminder_channel: request.reminder_channel,
                reminder_destination: number
                    .as_deref()
                    .map(|number| self.link_key.reminder_destination(event_id, number)),
                booked_at: now,
            },
        )
        .await?;
        if !inserted {
            return Err(BookingError::SlotUnavailable);
        }
        repo::booking::mark_link_booked(tx, unit, link_id, now).await?;
        if let Some(pool_id) = link.pool_id {
            repo::booking::move_cursor(tx, unit, pool_id, chosen.interviewer).await?;
        }
        repo::audit_logs::append(
            tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: Actor::Candidate(candidate_id),
                subject: Subject::Candidate(candidate_id),
                event: AuditEvent::SchedulingBooked {
                    event_id,
                    link_id,
                    interviewer_user_id: chosen.interviewer,
                    pool_id: link.pool_id,
                    reminder_channel: request.reminder_channel.as_str(),
                    consent_text: number.as_ref().map(|_| match candidate.locale {
                        NoticeLocale::EnUs => "scheduling/reminder_channel_consent.en-US.txt",
                        NoticeLocale::PtBr => "scheduling/reminder_channel_consent.pt-BR.txt",
                    }),
                },
                trace_id: request.trace_id.clone(),
                occurred_at: now,
            },
        )
        .await?;
        let input = CalendarSyncInput {
            organization_id: context.organization().as_uuid(),
            event_id: event_id.as_uuid(),
        };
        self.queue.enqueue(tx.conn(), &input).await?;
        reminders::write(
            tx,
            self.reminders,
            &reminders::Booked {
                unit,
                event: event_id,
                starts_at: start,
                channel: request.reminder_channel,
                at: now,
            },
        )
        .await?;
        Ok(Booked {
            event_id,
            interviewer: chosen.interviewer,
        })
    }

    /// The reminder channel against what the candidate can be offered now (spec §7.8), under
    /// the candidate lock. The number of a messaging choice; `None` for email and for none.
    async fn check_reminder_choice(
        &self,
        tx: &mut TenantTx,
        context: &SchedulingContext,
        request: &BookingRequest,
        link: &LockedLink,
        candidate: &repo::candidates::Candidate,
    ) -> Result<Option<String>, BookingError> {
        let kind = match (request.reminder_channel, &candidate.email) {
            (ReminderChannel::Email, Some(_)) | (ReminderChannel::None, None) => return Ok(None),
            (ReminderChannel::Email, None) => {
                return Err(BookingError::ReminderDestinationChanged);
            }
            (ReminderChannel::None, Some(_)) => return Err(BookingError::ReminderChannelRefused),
            (ReminderChannel::Whatsapp, _) => ChannelKind::Whatsapp,
            (ReminderChannel::Sms, _) => ChannelKind::Sms,
        };
        let messaging = self.messaging.ok_or(BookingError::ReminderChannelRefused)?;
        let country = repo::jobs::get(tx, context.unit(), link.job_id)
            .await?
            .ok_or(BookingError::InvalidToken)?
            .content
            .location
            .country;
        let phone = candidate.phone.as_deref();
        let route = messaging::route(tx, messaging, country, phone, kind, None).await?;
        let refused = match route {
            Err(Unusable::Unavailable) => return Err(BookingError::ReminderChannelRefused),
            route => route.is_err(),
        };
        let number = messaging::number(phone, country)
            .filter(|number| {
                request.reminder_offer.as_deref().is_some_and(|offer| {
                    self.link_key.accepts_reminder_offer(
                        offer,
                        context.link(),
                        context.link_version(),
                        request.reminder_channel.as_str(),
                        number,
                    )
                })
            })
            .ok_or(BookingError::ReminderDestinationChanged)?;
        // A stop on the number the candidate was shown.
        if refused {
            return Err(BookingError::ReminderChannelRefused);
        }
        Ok(Some(number))
    }

    fn skips_interviewer_lock(&self) -> bool {
        #[cfg(feature = "test-support")]
        {
            self.seam.skips_interviewer_lock()
        }
        #[cfg(not(feature = "test-support"))]
        {
            false
        }
    }
}

/// Spec §7.4 and §6.1 against the one clock reading: on the grid, in the future, after the
/// notice, and within the horizon.
pub(super) fn check_start(
    start: Timestamp,
    now: Timestamp,
    link: &LockedLink,
) -> Result<(), BookingError> {
    let ahead = start.duration_since(now);
    let notice = SignedDuration::from_mins(link.min_notice_minutes.into());
    let horizon = SignedDuration::from_hours(i64::from(link.horizon_days) * 24);
    let on_grid = start.subsec_nanosecond() == 0 && start.as_second() % GRID_SECONDS == 0;
    if on_grid && ahead.is_positive() && ahead >= notice && ahead <= horizon {
        Ok(())
    } else {
        Err(BookingError::StartRefused)
    }
}

/// The interviewers of the snapshot who are still what step 1 saw: a member of the link's pool
/// with access to the unit, the same active connection, and the same preferences.
async fn still_eligible<'a>(
    tx: &mut TenantTx,
    context: &SchedulingContext,
    members: &[UserId],
    snapshot: &'a [EligibleInterviewer],
    connections: &[ConnectionRow],
) -> Result<Vec<(&'a EligibleInterviewer, Preferences)>, DbError> {
    let users: Vec<UserId> = snapshot
        .iter()
        .map(|eligible| eligible.interviewer)
        .filter(|user| members.contains(user))
        .collect();
    let access = repo::scheduling::interviewers(tx, context.unit(), &users).await?;
    let mut eligible = Vec::new();
    for seen in snapshot {
        let has_access = access
            .iter()
            .any(|user| user.user_id == seen.interviewer && user.has_access);
        let same_connection = connections.iter().any(|connection| {
            connection.user_id == seen.interviewer
                && connection.active
                && connection.id == seen.connection_id
                && connection.provider == seen.provider.as_str()
                && connection.provider_account_id == seen.provider_account_id
                && connection.revision == seen.connection_revision
        });
        if !has_access || !same_connection {
            continue;
        }
        if let Some(preferences) = repo::scheduling::get_preferences(tx, seen.interviewer)
            .await?
            .filter(|preferences| preferences.revision == seen.preferences_revision)
        {
            eligible.push((seen, preferences));
        }
    }
    Ok(eligible)
}
