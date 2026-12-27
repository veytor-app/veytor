//! The reference for the availability solver: every grid start, checked against the four rules of
//! the scheduling spec §6.2 one by one. It shares nothing with `solve` but the conversion of one
//! instant to a wall-clock time.

use jiff::Timestamp;

use crate::scheduling::availability::{AvailabilityQuery, InterviewerCalendar, InterviewerSlots};

const MINUTE: i128 = 60_000_000_000;
const GRID: i128 = 15 * MINUTE;

/// What `solve` must answer, found by trying every start. Test only.
pub fn solve_brute_force(query: &AvailabilityQuery) -> Vec<InterviewerSlots> {
    query
        .interviewers
        .iter()
        .map(|calendar| InterviewerSlots {
            interviewer: calendar.interviewer,
            starts: starts(query, calendar),
        })
        .collect()
}

fn starts(query: &AvailabilityQuery, calendar: &InterviewerCalendar) -> Vec<Timestamp> {
    let earliest = query.from.max(query.not_before).as_nanosecond();
    let mut start = earliest.div_euclid(GRID) * GRID;
    if start < earliest {
        start += GRID;
    }
    let mut found = Vec::new();
    while start < query.to.as_nanosecond() {
        let end = start + i128::from(query.duration_minutes) * MINUTE;
        if end > start
            && outside_busy(calendar, start, end)
            && outside_bookings(calendar, start, end)
            && below_the_daily_cap(calendar, instant(start))
            && inside_working_hours(calendar, start, end)
        {
            found.push(instant(start));
        }
        start += GRID;
    }
    found
}

fn instant(nanoseconds: i128) -> Timestamp {
    Timestamp::from_nanosecond(nanoseconds).expect("a test instant is in range")
}

/// Whether the half-open ranges `[a, b)` and `[c, d)` share an instant.
fn intersect(a: i128, b: i128, c: i128, d: i128) -> bool {
    a.max(c) < b.min(d)
}

/// Rule 1, minute by minute.
fn inside_working_hours(calendar: &InterviewerCalendar, start: i128, end: i128) -> bool {
    let mut at = start;
    while at < end {
        let wall = calendar.time_zone.wall_clock(instant(at));
        let minute = i32::from(wall.hour()) * 60 + i32::from(wall.minute());
        let weekday = wall.date().weekday().to_monday_zero_offset();
        let working = calendar
            .weekly_hours
            .on(weekday.unsigned_abs().into())
            .iter()
            .any(|hours| {
                i32::from(hours.start_minute()) <= minute && minute < i32::from(hours.end_minute())
            });
        if !working {
            return false;
        }
        at += MINUTE;
    }
    true
}

/// Rule 2.
fn outside_busy(calendar: &InterviewerCalendar, start: i128, end: i128) -> bool {
    let buffer = i128::from(calendar.buffer_minutes) * MINUTE;
    calendar.busy.iter().all(|busy| {
        !intersect(
            start,
            end,
            busy.start.as_nanosecond() - buffer,
            busy.end.as_nanosecond() + buffer,
        )
    })
}

/// Rule 3.
fn outside_bookings(calendar: &InterviewerCalendar, start: i128, end: i128) -> bool {
    let buffer = i128::from(calendar.buffer_minutes) * MINUTE;
    calendar.booked.iter().all(|booked| {
        !intersect(
            start,
            end + buffer,
            booked.blocked.start.as_nanosecond(),
            booked.blocked.end.as_nanosecond(),
        ) && !intersect(
            start,
            end,
            booked.start.as_nanosecond() - buffer,
            booked.end.as_nanosecond() + buffer,
        )
    })
}

/// Rule 4.
fn below_the_daily_cap(calendar: &InterviewerCalendar, start: Timestamp) -> bool {
    let date = calendar.time_zone.wall_clock(start).date();
    let taken = calendar
        .booked
        .iter()
        .filter(|booked| calendar.time_zone.wall_clock(booked.start).date() == date)
        .count();
    taken < usize::from(calendar.daily_cap)
}
