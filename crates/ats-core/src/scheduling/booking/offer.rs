//! Step 1 of a booking and the slot list (interview scheduling spec §7.6): who can interview and
//! when, from the eligibility records, Veytor's bookings, and live free/busy. No lock is held,
//! and no transaction is open while a provider answers. The booking transaction trusts none of
//! it without checking it again.

use std::collections::BTreeSet;

use futures_util::future::join_all;
use jiff::{SignedDuration, Timestamp};

use super::SchedulingLinkStatus;
use super::access::SchedulingContext;
use super::book::{EligibleInterviewer, check_start};
use crate::db::DbError;
use crate::repo;
use crate::repo::booking::LockedLink;
use crate::scheduling::Interval;
use crate::scheduling::availability::{AvailabilityQuery, InterviewerCalendar, solve};
use crate::scheduling::connections::{self, Context, Usable};
use crate::scheduling::pools::Eligibility;
use crate::scheduling::tz;
use crate::tenancy::{TenantScope, TenantTx};

/// How far from the start the bookings are read that the daily cap can depend on.
pub(crate) const EVENTS_AROUND: SignedDuration = SignedDuration::from_hours(6 * 24);

#[derive(Debug, thiserror::Error)]
pub enum OfferError {
    #[error("the booking link does not work")]
    InvalidToken,
    #[error("the link already has a booking")]
    LinkAlreadyBooked,
    /// Off the grid, inside the notice period, past the horizon, or not in the future.
    #[error("the chosen time cannot be booked")]
    StartRefused,
    /// No eligible interviewer's calendar answered.
    #[error("no calendar answered")]
    CalendarUnavailable,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// What a candidate asks to see.
#[derive(Debug, Clone, Copy)]
pub enum Wanted {
    /// Every start with `from <= start < to`, cut to the notice and the horizon.
    Window { from: Timestamp, to: Timestamp },
    /// The one start of a booking.
    Start(Timestamp),
}

/// No `Debug`: the snapshot names provider accounts.
pub struct Offer {
    pub duration_minutes: u16,
    /// The database's clock when the link was read.
    pub now: Timestamp,
    /// Each eligible interviewer whose calendar answered, with their free starts.
    pub interviewers: Vec<(EligibleInterviewer, Vec<Timestamp>)>,
}

impl Offer {
    /// The union of the free starts, in time order.
    pub fn starts(&self) -> Vec<Timestamp> {
        let union: BTreeSet<Timestamp> = self
            .interviewers
            .iter()
            .flat_map(|(_, starts)| starts.iter().copied())
            .collect();
        union.into_iter().collect()
    }

    /// The snapshot of the booking: who was free at `start`.
    pub fn free_at(&self, start: Timestamp) -> Vec<EligibleInterviewer> {
        self.interviewers
            .iter()
            .filter(|(_, starts)| starts.contains(&start))
            .map(|(eligible, _)| eligible.clone())
            .collect()
    }
}

struct Seen {
    calendar: InterviewerCalendar,
    preferences_revision: i64,
    used: Usable,
    provider_account_id: String,
}

/// What `wanted` of the context's link can be booked now.
pub async fn offer(
    context: Context<'_>,
    link: &SchedulingContext,
    wanted: Wanted,
) -> Result<Offer, OfferError> {
    let scope = TenantScope::new(link.organization());
    let mut tx = TenantTx::begin(context.pool, &scope).await?;
    let terms = repo::booking::read_link(&mut tx, link.unit(), link.link())
        .await?
        .filter(|row| row.link_version == link.link_version())
        .ok_or(OfferError::InvalidToken)?;
    match terms.status {
        SchedulingLinkStatus::Open => {}
        SchedulingLinkStatus::Booked => return Err(OfferError::LinkAlreadyBooked),
        _ => return Err(OfferError::InvalidToken),
    }
    let now = repo::booking::clock(tx.conn()).await?;
    let (from, to, pad) = match wanted {
        Wanted::Start(start) => {
            check_start(start, now, &terms).map_err(|_| OfferError::StartRefused)?;
            (
                start,
                start + SignedDuration::from_secs(1),
                SignedDuration::from_hours(24),
            )
        }
        Wanted::Window { from, to } => {
            let notice = SignedDuration::from_mins(terms.min_notice_minutes.into());
            // A start at the horizon itself can be booked; `to` is not included.
            let horizon = SignedDuration::from_hours(i64::from(terms.horizon_days) * 24)
                + SignedDuration::from_secs(1);
            (
                from.max(now + notice),
                to.min(now + horizon),
                SignedDuration::from_mins(120),
            )
        }
    };
    let mut offer = Offer {
        duration_minutes: terms.duration_minutes,
        now,
        interviewers: Vec::new(),
    };
    if from >= to {
        return Ok(offer);
    }
    let seen = eligible(&mut tx, context, link, &terms, from, to).await?;
    tx.commit().await?;
    if seen.is_empty() {
        return Ok(offer);
    }

    let duration = SignedDuration::from_mins(terms.duration_minutes.into());
    let window = Interval {
        start: from - pad,
        end: to + duration + pad,
    };
    let answers = join_all(seen.iter().map(|seen| async move {
        let provider = context.providers.get(seen.used.provider)?;
        Some(provider.free_busy(&seen.used.credential, window).await)
    }))
    .await;

    let mut calendars = Vec::new();
    let mut kept = Vec::new();
    for (mut seen, answer) in seen.into_iter().zip(answers) {
        let failure = answer
            .as_ref()
            .and_then(|answer| answer.as_ref().err().copied());
        // What a call left behind is recorded again by the next call, so a failure to record it
        // does not stop this answer.
        if let Err(error) = connections::record_call(context, &scope, &seen.used, failure).await {
            tracing::warn!(%error, "a calendar call was not recorded");
        }
        match answer {
            Some(Ok(busy)) => {
                seen.calendar.busy = busy;
                kept.push((
                    EligibleInterviewer {
                        interviewer: seen.calendar.interviewer,
                        preferences_revision: seen.preferences_revision,
                        connection_id: seen.used.credential.connection_id,
                        provider: seen.used.provider,
                        provider_account_id: seen.provider_account_id,
                        connection_revision: seen.used.revision,
                    },
                    seen.calendar.interviewer,
                ));
                calendars.push(seen.calendar);
            }
            Some(Err(error)) => tracing::warn!(
                connection_id = %seen.used.credential.connection_id,
                %error,
                "free/busy was not read"
            ),
            None => tracing::warn!("a connection names a provider with no client"),
        }
    }
    if calendars.is_empty() {
        return Err(OfferError::CalendarUnavailable);
    }
    let found = solve(&AvailabilityQuery {
        from,
        to,
        duration_minutes: terms.duration_minutes,
        not_before: now,
        interviewers: calendars,
    });
    offer.interviewers = kept
        .into_iter()
        .map(|(eligible, id)| {
            let starts = found
                .iter()
                .find(|slots| slots.interviewer == id)
                .map(|slots| slots.starts.clone())
                .unwrap_or_default();
            (eligible, starts)
        })
        .collect();
    Ok(offer)
}

/// The link's interviewers who can be booked now (P2), with what the solver needs of them.
async fn eligible(
    tx: &mut TenantTx,
    context: Context<'_>,
    link: &SchedulingContext,
    terms: &LockedLink,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<Seen>, OfferError> {
    let users = match terms.pool_id {
        Some(pool) => repo::scheduling::pool_members(tx, link.unit(), &[pool])
            .await?
            .into_iter()
            .map(|(_, user)| user)
            .collect(),
        None => terms.interviewer_user_id.into_iter().collect::<Vec<_>>(),
    };
    let interviewers = repo::scheduling::interviewers(tx, link.unit(), &users).await?;
    let mut seen = Vec::new();
    for interviewer in interviewers
        .iter()
        .filter(|interviewer| interviewer.eligibility() == Eligibility::Eligible)
    {
        let user = interviewer.user_id;
        let Some(preferences) = repo::scheduling::get_preferences(tx, user).await? else {
            continue;
        };
        let values = &preferences.values;
        let (Ok(time_zone), Some(weekly_hours), Ok(buffer_minutes), Ok(daily_cap)) = (
            tz::zone(&values.time_zone),
            values.weekly_hours.for_solver(),
            u16::try_from(values.buffer_minutes),
            u16::try_from(values.daily_cap),
        ) else {
            continue;
        };
        // Without keys no stored token opens: every calendar is then unavailable.
        let keys = context.keys.ok_or(OfferError::CalendarUnavailable)?;
        let Some(used) = connections::usable(tx, keys, user).await? else {
            continue;
        };
        let Some(connection) = repo::calendar_connections::get(tx, user).await? else {
            continue;
        };
        let booked =
            repo::booking::confirmed_events(tx, user, from - EVENTS_AROUND, to + EVENTS_AROUND)
                .await?;
        seen.push(Seen {
            calendar: InterviewerCalendar {
                interviewer: user,
                time_zone,
                weekly_hours,
                buffer_minutes,
                daily_cap,
                busy: Vec::new(),
                booked,
            },
            preferences_revision: preferences.revision,
            used,
            provider_account_id: connection.provider_account_id,
        });
    }
    Ok(seen)
}
