//! Which times an interviewer is free (scheduling spec §6).
//!
//! Pure: no clock, no database, no provider. The caller gathers the input. The rules a slot
//! satisfies are those of §6.2; `solve` applies them as a sweep over instants.

use std::collections::HashMap;

use jiff::civil::Date;
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

use crate::ids::UserId;
use crate::scheduling::Interval;
use crate::scheduling::tz::Zone;

const SECOND: i128 = 1_000_000_000;
const MINUTE: i128 = 60 * SECOND;
/// A slot starts on a multiple of this many nanoseconds of UTC.
const GRID: i128 = 15 * MINUTE;

/// The longest window that is asked for at once: the 14 days of spec §7.3 as elapsed time.
pub const MAX_WINDOW_HOURS: i64 = 14 * 24;

/// The window is empty, too long, or outside the years a calendar can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the window must end after it starts, and span at most 336 hours")]
pub struct WindowInvalid;

impl WindowInvalid {
    /// The stable code of this failure.
    pub fn code(self) -> &'static str {
        "scheduling.window_invalid"
    }
}

/// The check of every window that comes from a request, before any provider call and before
/// [`solve`], whose cost grows with the window and which has no limit of its own.
pub fn check_window(from: Timestamp, to: Timestamp) -> Result<(), WindowInvalid> {
    let longest = SignedDuration::from_hours(MAX_WINDOW_HOURS);
    // 9000-01-01T00:00:00Z: nothing a calculation adds to the window overflows below it.
    const LAST_SECOND: i64 = 221_845_392_000;
    let valid = from >= Timestamp::UNIX_EPOCH
        && to.as_second() < LAST_SECOND
        && from < to
        && to.duration_since(from) <= longest;
    valid.then_some(()).ok_or(WindowInvalid)
}

/// Wall-clock working time within one day, `[start, end)` in minutes after midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayInterval {
    start_minute: u16,
    end_minute: u16,
}

impl DayInterval {
    /// `None` unless `start_minute < end_minute` and `end_minute` is at most 24:00.
    pub fn new(start_minute: u16, end_minute: u16) -> Option<Self> {
        (start_minute < end_minute && end_minute <= 24 * 60).then_some(Self {
            start_minute,
            end_minute,
        })
    }

    pub fn start_minute(self) -> u16 {
        self.start_minute
    }

    pub fn end_minute(self) -> u16 {
        self.end_minute
    }
}

/// The working hours of each weekday, Monday first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeeklyHours([Vec<DayInterval>; 7]);

impl WeeklyHours {
    pub fn new(days: [Vec<DayInterval>; 7]) -> Self {
        Self(days)
    }

    /// The hours of a weekday, counted from Monday as 0. None past Sunday.
    pub fn on(&self, days_from_monday: usize) -> &[DayInterval] {
        self.0.get(days_from_monday).map_or(&[], Vec::as_slice)
    }
}

/// A confirmed interview of the interviewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BookedInterview {
    pub start: Timestamp,
    pub end: Timestamp,
    /// The range the booking holds, with the buffer of the time it was made.
    pub blocked: Interval,
}

/// What decides one interviewer's free times.
#[derive(Debug, Clone)]
pub struct InterviewerCalendar {
    pub interviewer: UserId,
    pub time_zone: Zone,
    pub weekly_hours: WeeklyHours,
    pub buffer_minutes: u16,
    pub daily_cap: u16,
    /// The calendar provider's busy time.
    pub busy: Vec<Interval>,
    pub booked: Vec<BookedInterview>,
}

/// Which starts are asked for. The caller validates the ranges of the values.
#[derive(Debug, Clone)]
pub struct AvailabilityQuery {
    /// Starts lie in `[from, to)`; a slot may end after `to`.
    pub from: Timestamp,
    pub to: Timestamp,
    /// The length of a slot. No slot has a length of 0.
    pub duration_minutes: u16,
    /// The earliest start the notice period allows.
    pub not_before: Timestamp,
    pub interviewers: Vec<InterviewerCalendar>,
}

/// The free starts of one interviewer, sorted and without repeats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterviewerSlots {
    pub interviewer: UserId,
    pub starts: Vec<Timestamp>,
}

/// The free starts of each interviewer, in the order of the query.
pub fn solve(query: &AvailabilityQuery) -> Vec<InterviewerSlots> {
    query
        .interviewers
        .iter()
        .map(|calendar| InterviewerSlots {
            interviewer: calendar.interviewer,
            starts: free_starts(query, calendar),
        })
        .collect()
}

/// A half-open range of nanoseconds since the Unix epoch.
type Range = (i128, i128);

fn free_starts(query: &AvailabilityQuery, calendar: &InterviewerCalendar) -> Vec<Timestamp> {
    let duration = i128::from(query.duration_minutes) * MINUTE;
    let earliest = query.from.max(query.not_before).as_nanosecond();
    let latest = query.to.as_nanosecond();
    if duration == 0 || earliest >= latest {
        return Vec::new();
    }
    // Nothing outside this stretch can hold a slot that starts in the window.
    let working = working_ranges(calendar, (earliest, latest + duration));
    let blocked = blocked_ranges(calendar);
    let mut booked_on: HashMap<Date, usize> = HashMap::new();
    for booked in &calendar.booked {
        let date = calendar.time_zone.wall_clock(booked.start).date();
        *booked_on.entry(date).or_default() += 1;
    }

    let mut starts = Vec::new();
    let mut next_blocked = 0;
    for (from, to) in working {
        let mut start = on_grid(from);
        while start + duration <= to && start < latest {
            while blocked.get(next_blocked).is_some_and(|b| b.1 <= start) {
                next_blocked += 1;
            }
            if let Some(&(blocked_from, blocked_to)) = blocked.get(next_blocked)
                && blocked_from < start + duration
            {
                start = on_grid(blocked_to);
                continue;
            }
            if let Ok(instant) = Timestamp::from_nanosecond(start) {
                let date = calendar.time_zone.wall_clock(instant).date();
                if booked_on.get(&date).copied().unwrap_or(0) < usize::from(calendar.daily_cap) {
                    starts.push(instant);
                }
            }
            start += GRID;
        }
    }
    starts
}

/// The first grid instant at or after `instant`.
fn on_grid(instant: i128) -> i128 {
    let below = instant.div_euclid(GRID) * GRID;
    if below < instant { below + GRID } else { below }
}

/// The instants within `window` whose wall-clock time is a working time, merged.
///
/// Built offset by offset, so a skipped hour holds no instant and a repeated hour holds twice
/// as many.
fn working_ranges(calendar: &InterviewerCalendar, window: Range) -> Vec<Range> {
    let seconds =
        |nanoseconds: i128| i64::try_from(nanoseconds.div_euclid(SECOND)).unwrap_or(i64::MAX);
    let spans = calendar
        .time_zone
        .offset_spans(seconds(window.0), seconds(window.1) + 1);
    let mut ranges = Vec::new();
    for span in spans {
        // The wall-clock times this offset shows, written as if they were UTC.
        let local_start = span.start.saturating_add(span.offset);
        let local_end = span.end.saturating_add(span.offset);
        let Ok(first) = Timestamp::from_second(local_start) else {
            continue;
        };
        let mut date = Offset::UTC.to_datetime(first).date();
        while let Some(midnight) = Offset::UTC
            .to_timestamp(date.at(0, 0, 0, 0))
            .ok()
            .map(Timestamp::as_second)
            .filter(|&midnight| midnight < local_end)
        {
            let weekday = date.weekday().to_monday_zero_offset().unsigned_abs();
            for hours in calendar.weekly_hours.on(weekday.into()) {
                let from = (midnight + i64::from(hours.start_minute) * 60).max(local_start);
                let to = (midnight + i64::from(hours.end_minute) * 60).min(local_end);
                if from < to {
                    ranges.push((
                        i128::from(from - span.offset) * SECOND,
                        i128::from(to - span.offset) * SECOND,
                    ));
                }
            }
            let Ok(next) = date.tomorrow() else { break };
            date = next;
        }
    }
    let mut ranges = merged(ranges);
    for range in &mut ranges {
        range.0 = range.0.max(window.0);
    }
    ranges.retain(|range| range.0 < range.1);
    ranges
}

/// The instants no slot may touch: rules 2 and 3 as ranges a slot must not intersect.
fn blocked_ranges(calendar: &InterviewerCalendar) -> Vec<Range> {
    let buffer = i128::from(calendar.buffer_minutes) * MINUTE;
    let busy = calendar.busy.iter().map(|busy| {
        (
            busy.start.as_nanosecond() - buffer,
            busy.end.as_nanosecond() + buffer,
        )
    });
    // `[s, e + buffer)` misses a blocked range exactly when `[s, e)` misses that range begun
    // one buffer earlier.
    let held = calendar
        .booked
        .iter()
        .map(|booked| booked.blocked)
        .filter(|blocked| blocked.start < blocked.end)
        .map(|blocked| {
            (
                blocked.start.as_nanosecond() - buffer,
                blocked.end.as_nanosecond(),
            )
        });
    let before = calendar.booked.iter().map(|booked| {
        (
            booked.start.as_nanosecond() - buffer,
            booked.end.as_nanosecond() + buffer,
        )
    });
    merged(busy.chain(held).chain(before).collect())
}

/// Sorted, with no empty range and none that overlap or touch.
fn merged(mut ranges: Vec<Range>) -> Vec<Range> {
    ranges.retain(|range| range.0 < range.1);
    ranges.sort_unstable();
    let mut merged: Vec<Range> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.0 <= last.1 => last.1 = last.1.max(range.1),
            _ => merged.push(range),
        }
    }
    merged
}
