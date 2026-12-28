//! The availability preview of a pool (spec §7.3): the solver over live free/busy, for staff.
//!
//! What a calendar holds stays here. The answer has slot starts and who is free for each, never
//! a busy interval.

use std::collections::BTreeMap;

use futures_util::future::join_all;
use jiff::{SignedDuration, Timestamp};

use crate::db::DbError;
use crate::ids::{BusinessUnitId, InterviewerPoolId, UserId};
use crate::repo;
use crate::scheduling::Interval;
use crate::scheduling::availability::{
    AvailabilityQuery, InterviewerCalendar, WindowInvalid, check_window, solve,
};
use crate::scheduling::booking::offer::EVENTS_AROUND;
use crate::scheduling::calendar::CalendarError;
use crate::scheduling::connections::{self, Context, Usable};
use crate::scheduling::pools::{self, Eligibility, Interviewer, PoolError};
use crate::scheduling::tz;
use crate::tenancy::{TenantScope, TenantTx};

pub const MIN_DURATION_MINUTES: u32 = 15;
pub const MAX_DURATION_MINUTES: u32 = 240;

/// What the caller asks for, not yet checked.
#[derive(Debug, Clone, Copy)]
pub struct Query {
    pub from: Timestamp,
    pub to: Timestamp,
    pub duration_minutes: u32,
}

/// Whether a member can be booked now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberState {
    Known(Eligibility),
    /// Eligible on record, but the provider did not give their free/busy.
    ProviderUnavailable,
}

/// No `Debug`: the name is personal data.
pub struct Member {
    pub user_id: UserId,
    pub display_name: String,
    pub state: MemberState,
    pub slot_count: usize,
}

pub struct Preview {
    /// In the pool's rotation order.
    pub members: Vec<Member>,
    /// By start, with the members who are free for it, in rotation order.
    pub slots: Vec<(Timestamp, Vec<UserId>)>,
}

#[derive(Debug, thiserror::Error)]
pub enum PreviewError {
    #[error("no such pool in the business unit")]
    NotFound,
    #[error(transparent)]
    Window(#[from] WindowInvalid),
    #[error("a slot lasts 15 to 240 minutes")]
    Duration,
    #[error("no encryption keys are configured")]
    NoKeys,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// What one eligible member brings to the solver, before their free/busy is known.
struct Candidate {
    calendar: InterviewerCalendar,
    used: Usable,
}

/// The preview of one pool from `now` on. Provider calls run outside any transaction and all at
/// once; each keeps the deadline of the provider contract.
pub async fn preview(
    context: Context<'_>,
    scope: &TenantScope,
    unit: BusinessUnitId,
    pool_id: InterviewerPoolId,
    query: Query,
) -> Result<Preview, PreviewError> {
    check_window(query.from, query.to)?;
    let duration_minutes = u16::try_from(query.duration_minutes)
        .ok()
        .filter(|_| (MIN_DURATION_MINUTES..=MAX_DURATION_MINUTES).contains(&query.duration_minutes))
        .ok_or(PreviewError::Duration)?;
    let now = context.guard.clock.now();

    let mut tx = TenantTx::begin(context.pool, scope).await?;
    let pool = pools::get(&mut tx, unit, pool_id)
        .await
        .map_err(|error| match error {
            PoolError::Db(error) => PreviewError::Db(error),
            _ => PreviewError::NotFound,
        })?;
    let mut members = Vec::with_capacity(pool.members.len());
    let mut candidates = Vec::new();
    for member in pool.members {
        let mut state = MemberState::Known(member.eligibility());
        if state == MemberState::Known(Eligibility::Eligible) {
            match candidate(&mut tx, context, &member, &query).await? {
                Ok(found) => candidates.push(found),
                Err(reason) => state = reason,
            }
        }
        members.push(Member {
            user_id: member.user_id,
            display_name: member.display_name,
            state,
            slot_count: 0,
        });
    }
    tx.commit().await?;

    let duration = SignedDuration::from_mins(duration_minutes.into());
    let answers = join_all(candidates.iter().map(|candidate| async {
        let provider = context.providers.get(candidate.used.provider)?;
        // Busy time that ends a buffer before the window, or starts a buffer after its last
        // slot, still blocks a slot.
        let buffer = SignedDuration::from_mins(candidate.calendar.buffer_minutes.into());
        let window = Interval {
            start: query.from - buffer,
            end: query.to + duration + buffer,
        };
        Some(provider.free_busy(&candidate.used.credential, window).await)
    }))
    .await;

    let mut calendars = Vec::new();
    for (mut candidate, answer) in candidates.into_iter().zip(answers) {
        let user_id = candidate.calendar.interviewer;
        let failure = answer
            .as_ref()
            .and_then(|answer| answer.as_ref().err().copied());
        // A preview that cannot record what a call left behind still answers: the next call
        // meets the same provider answer again.
        if let Err(error) = connections::record_call(context, scope, &candidate.used, failure).await
        {
            tracing::warn!(%error, "a calendar call was not recorded");
        }
        let state = match answer {
            Some(Ok(busy)) => {
                candidate.calendar.busy = busy;
                calendars.push(candidate.calendar);
                continue;
            }
            Some(Err(error)) => {
                tracing::warn!(
                    connection_id = %candidate.used.credential.connection_id,
                    %error,
                    "free/busy was not read"
                );
                match error {
                    CalendarError::NeedsReconnect { .. } => {
                        MemberState::Known(Eligibility::NeedsReconnect)
                    }
                    _ => MemberState::ProviderUnavailable,
                }
            }
            // The deployment has no client for this provider any more.
            None => MemberState::ProviderUnavailable,
        };
        if let Some(member) = members.iter_mut().find(|member| member.user_id == user_id) {
            member.state = state;
        }
    }

    let found = solve(&AvailabilityQuery {
        from: query.from,
        to: query.to,
        duration_minutes,
        not_before: now,
        interviewers: calendars,
    });
    let mut slots: BTreeMap<Timestamp, Vec<UserId>> = BTreeMap::new();
    for interviewer in found {
        if let Some(member) = members
            .iter_mut()
            .find(|member| member.user_id == interviewer.interviewer)
        {
            member.slot_count = interviewer.starts.len();
        }
        for start in interviewer.starts {
            slots
                .entry(start)
                .or_default()
                .push(interviewer.interviewer);
        }
    }
    Ok(Preview {
        members,
        slots: slots.into_iter().collect(),
    })
}

/// The preferences and the credential of an eligible member, or why they have none after all.
async fn candidate(
    tx: &mut TenantTx,
    context: Context<'_>,
    member: &Interviewer,
    query: &Query,
) -> Result<Result<Candidate, MemberState>, PreviewError> {
    let no_preferences = MemberState::Known(Eligibility::NoPreferences);
    let Some(preferences) = repo::scheduling::get_preferences(tx, member.user_id).await? else {
        return Ok(Err(no_preferences));
    };
    let values = preferences.values;
    let (Ok(time_zone), Some(weekly_hours), Ok(buffer_minutes), Ok(daily_cap)) = (
        tz::zone(&values.time_zone),
        values.weekly_hours.for_solver(),
        u16::try_from(values.buffer_minutes),
        u16::try_from(values.daily_cap),
    ) else {
        return Ok(Err(no_preferences));
    };
    let keys = context.keys.ok_or(PreviewError::NoKeys)?;
    let Some(used) = connections::usable(tx, keys, member.user_id).await? else {
        return Ok(Err(MemberState::ProviderUnavailable));
    };
    let booked = repo::booking::confirmed_events(
        tx,
        member.user_id,
        query.from - EVENTS_AROUND,
        query.to + EVENTS_AROUND,
    )
    .await?;
    Ok(Ok(Candidate {
        calendar: InterviewerCalendar {
            interviewer: member.user_id,
            time_zone,
            weekly_hours,
            buffer_minutes,
            daily_cap,
            busy: Vec::new(),
            booked,
        },
        used,
    }))
}
