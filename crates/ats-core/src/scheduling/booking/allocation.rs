//! Which interviewer a booking tries first (interview scheduling spec §7.7).
//!
//! Pure: no clock and no database. The caller reads the pool's members, its cursor, and the
//! interviews under its locks.

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::{SignedDuration, ToSpan};

use crate::ids::UserId;
use crate::scheduling::availability::{
    AvailabilityQuery, BookedInterview, DayInterval, InterviewerCalendar, WeeklyHours, solve,
};
use crate::scheduling::pools::Allocation;
use crate::scheduling::tz::Zone;

/// Days before and after the slot's local date that `least_busy` counts.
const LEAST_BUSY_DAYS_AROUND: i32 = 3;

/// One member who may take a booking.
#[derive(Debug, Clone)]
pub struct Contender {
    pub interviewer: UserId,
    pub time_zone: Zone,
    pub buffer_minutes: u16,
    pub daily_cap: u16,
    /// The member's confirmed interviews around the slot.
    pub booked: Vec<BookedInterview>,
}

/// The member who takes the booking: the first in [`order`] whom [`bookings_allow`] passes.
pub fn choose(
    allocation: Allocation,
    members: &[UserId],
    cursor: Option<UserId>,
    start: Timestamp,
    duration_minutes: u16,
    contenders: &[Contender],
) -> Option<UserId> {
    order(allocation, members, cursor, start, contenders)
        .into_iter()
        .find(|user| {
            contenders.iter().any(|contender| {
                contender.interviewer == *user
                    && bookings_allow(
                        start,
                        duration_minutes,
                        &contender.time_zone,
                        contender.buffer_minutes,
                        contender.daily_cap,
                        &contender.booked,
                    )
            })
        })
}

/// The `contenders` in the order a booking tries them. `members` is the pool in `position`
/// order; a contender who is not in it is left out. A single interviewer is a pool of one.
pub fn order(
    allocation: Allocation,
    members: &[UserId],
    cursor: Option<UserId>,
    start: Timestamp,
    contenders: &[Contender],
) -> Vec<UserId> {
    let first = cursor
        .and_then(|cursor| members.iter().position(|member| *member == cursor))
        .map_or(0, |position| position + 1);
    let rotation = (0..members.len()).map(|offset| members[(first + offset) % members.len()]);
    let mut ordered: Vec<&Contender> = rotation
        .filter_map(|member| contenders.iter().find(|c| c.interviewer == member))
        .collect();
    if allocation == Allocation::LeastBusy {
        // Stable, so that ties stay in round-robin order.
        ordered.sort_by_key(|contender| interviews_around(contender, start));
    }
    ordered.into_iter().map(|c| c.interviewer).collect()
}

/// The interviews whose start falls in the 7 days that start 3 days before the slot's local
/// date, in the member's zone.
pub fn interviews_around(contender: &Contender, start: Timestamp) -> usize {
    let date = contender.time_zone.wall_clock(start).date();
    let shifted = |days: i32, fallback: Date| date.checked_add(days.days()).unwrap_or(fallback);
    let first = shifted(-LEAST_BUSY_DAYS_AROUND, Date::MIN);
    let last = shifted(LEAST_BUSY_DAYS_AROUND, Date::MAX);
    contender
        .booked
        .iter()
        .filter(|booked| {
            let day = contender.time_zone.wall_clock(booked.start).date();
            (first..=last).contains(&day)
        })
        .count()
}

/// Whether the interviewer's own interviews leave `start` free: rules 3 and 4 of spec §6.2,
/// with today's buffer and cap. Rules 1, 2, and 5 are not asked.
pub fn bookings_allow(
    start: Timestamp,
    duration_minutes: u16,
    time_zone: &Zone,
    buffer_minutes: u16,
    daily_cap: u16,
    booked: &[BookedInterview],
) -> bool {
    let all_day: Vec<DayInterval> = DayInterval::new(0, 24 * 60).into_iter().collect();
    let Ok(to) = start.checked_add(SignedDuration::from_secs(1)) else {
        return false;
    };
    solve(&AvailabilityQuery {
        from: start,
        to,
        duration_minutes,
        not_before: start,
        interviewers: vec![InterviewerCalendar {
            interviewer: UserId::new(),
            time_zone: time_zone.clone(),
            weekly_hours: WeeklyHours::new(std::array::from_fn(|_| all_day.clone())),
            buffer_minutes,
            daily_cap,
            busy: Vec::new(),
            booked: booked.to_vec(),
        }],
    })
    .iter()
    .any(|slots| slots.starts.contains(&start))
}
