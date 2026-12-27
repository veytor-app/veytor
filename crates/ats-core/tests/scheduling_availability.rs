//! The availability solver: hand-checked cases, the properties of the scheduling spec §6.3, and
//! the differential test against the brute force.

use ats_core::ids::UserId;
use ats_core::scheduling::Interval;
use ats_core::scheduling::availability::{
    AvailabilityQuery, BookedInterview, DayInterval, InterviewerCalendar, WeeklyHours, solve,
};
use ats_core::scheduling::tz;
use ats_core::testing::scheduling::solve_brute_force;
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use uuid::Uuid;

const ZONES: [&str; 9] = [
    "America/New_York",
    "America/Sao_Paulo",
    "Europe/Berlin",
    "Europe/London",
    "Australia/Sydney",
    "Australia/Lord_Howe",
    "Asia/Kolkata",
    "Asia/Kathmandu",
    "Pacific/Chatham",
];

/// Every change of offset of the nine zones in 2026 and 2027.
/// `the_table_holds_every_transition_of_the_nine_zones` keeps it complete.
const TRANSITIONS: [(&str, &[&str]); 9] = [
    (
        "America/New_York",
        &[
            "2026-03-08T07:00:00Z",
            "2026-11-01T06:00:00Z",
            "2027-03-14T07:00:00Z",
            "2027-11-07T06:00:00Z",
        ],
    ),
    ("America/Sao_Paulo", &[]),
    (
        "Europe/Berlin",
        &[
            "2026-03-29T01:00:00Z",
            "2026-10-25T01:00:00Z",
            "2027-03-28T01:00:00Z",
            "2027-10-31T01:00:00Z",
        ],
    ),
    (
        "Europe/London",
        &[
            "2026-03-29T01:00:00Z",
            "2026-10-25T01:00:00Z",
            "2027-03-28T01:00:00Z",
            "2027-10-31T01:00:00Z",
        ],
    ),
    (
        "Australia/Sydney",
        &[
            "2026-04-04T16:00:00Z",
            "2026-10-03T16:00:00Z",
            "2027-04-03T16:00:00Z",
            "2027-10-02T16:00:00Z",
        ],
    ),
    (
        "Australia/Lord_Howe",
        &[
            "2026-04-04T15:00:00Z",
            "2026-10-03T15:30:00Z",
            "2027-04-03T15:00:00Z",
            "2027-10-02T15:30:00Z",
        ],
    ),
    ("Asia/Kolkata", &[]),
    ("Asia/Kathmandu", &[]),
    (
        "Pacific/Chatham",
        &[
            "2026-04-04T14:00:00Z",
            "2026-09-26T14:00:00Z",
            "2027-04-03T14:00:00Z",
            "2027-09-25T14:00:00Z",
        ],
    ),
];

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn shifted(instant: Timestamp, minutes: i64) -> Timestamp {
    instant
        .checked_add(SignedDuration::from_mins(minutes))
        .unwrap()
}

fn interval(start: &str, end: &str) -> Interval {
    Interval {
        start: at(start),
        end: at(end),
    }
}

fn booked(start: &str, end: &str, buffer: i64) -> BookedInterview {
    BookedInterview {
        start: at(start),
        end: at(end),
        blocked: Interval {
            start: at(start),
            end: shifted(at(end), buffer),
        },
    }
}

/// The same intervals, in minutes of the day, on all seven days.
fn every_day(intervals: &[(u16, u16)]) -> WeeklyHours {
    let day: Vec<DayInterval> = intervals
        .iter()
        .map(|&(start, end)| DayInterval::new(start, end).unwrap())
        .collect();
    WeeklyHours::new(std::array::from_fn(|_| day.clone()))
}

fn calendar(zone: &str, weekly_hours: WeeklyHours) -> InterviewerCalendar {
    InterviewerCalendar {
        interviewer: UserId::from_uuid(Uuid::from_u128(1)),
        time_zone: tz::zone(zone).unwrap(),
        weekly_hours,
        buffer_minutes: 15,
        daily_cap: 3,
        busy: Vec::new(),
        booked: Vec::new(),
    }
}

fn query(from: &str, to: &str, calendar: InterviewerCalendar) -> AvailabilityQuery {
    AvailabilityQuery {
        from: at(from),
        to: at(to),
        duration_minutes: 60,
        not_before: at(from),
        interviewers: vec![calendar],
    }
}

/// The starts of the one interviewer, after checking them against the brute force.
fn starts(query: &AvailabilityQuery) -> Vec<Timestamp> {
    let solved = solve(query);
    assert_eq!(solved, solve_brute_force(query));
    solved[0].starts.clone()
}

fn texts(starts: &[Timestamp]) -> Vec<String> {
    starts.iter().map(ToString::to_string).collect()
}

fn local_times(query: &AvailabilityQuery, starts: &[Timestamp]) -> Vec<String> {
    let zone = &query.interviewers[0].time_zone;
    starts
        .iter()
        .map(|&start| zone.wall_clock(start).time().to_string())
        .collect()
}

#[test]
fn the_spring_forward_night_holds_five_hour_long_starts() {
    let query = query(
        "2026-03-08T00:00:00Z",
        "2026-03-09T00:00:00Z",
        calendar("America/New_York", every_day(&[(60, 240)])),
    );
    let found = starts(&query);
    assert_eq!(
        texts(&found),
        [
            "2026-03-08T06:00:00Z",
            "2026-03-08T06:15:00Z",
            "2026-03-08T06:30:00Z",
            "2026-03-08T06:45:00Z",
            "2026-03-08T07:00:00Z",
        ]
    );
    assert_eq!(
        local_times(&query, &found),
        ["01:00:00", "01:15:00", "01:30:00", "01:45:00", "03:00:00"]
    );
}

#[test]
fn the_repeated_hour_of_fall_back_is_two_hours_of_instants() {
    let query = query(
        "2026-11-01T00:00:00Z",
        "2026-11-02T00:00:00Z",
        calendar("America/New_York", every_day(&[(60, 120)])),
    );
    assert_eq!(
        texts(&starts(&query)),
        [
            "2026-11-01T05:00:00Z",
            "2026-11-01T05:15:00Z",
            "2026-11-01T05:30:00Z",
            "2026-11-01T05:45:00Z",
            "2026-11-01T06:00:00Z",
        ]
    );
}

#[test]
fn a_full_day_has_no_slot_and_leaves_the_next_one_alone() {
    let mut calendar = calendar("Europe/Berlin", every_day(&[(9 * 60, 17 * 60)]));
    calendar.booked = vec![
        booked("2026-06-01T07:00:00Z", "2026-06-01T08:00:00Z", 15),
        booked("2026-06-01T09:00:00Z", "2026-06-01T10:00:00Z", 15),
        booked("2026-06-01T11:00:00Z", "2026-06-01T12:00:00Z", 15),
    ];
    let query = query("2026-06-01T00:00:00Z", "2026-06-03T00:00:00Z", calendar);
    let found = starts(&query);
    assert_eq!(found.first(), Some(&at("2026-06-02T07:00:00Z")));
    assert_eq!(found.len(), 29);
}

#[test]
fn a_busy_block_keeps_its_buffer_on_both_sides() {
    let mut calendar = calendar("Etc/UTC", every_day(&[(0, 24 * 60)]));
    calendar.busy = vec![interval("2026-06-01T10:00:00Z", "2026-06-01T11:00:00Z")];
    let found = starts(&query(
        "2026-06-01T06:00:00Z",
        "2026-06-01T14:00:00Z",
        calendar,
    ));
    let before = found.iter().filter(|&&s| s < at("2026-06-01T10:00:00Z"));
    let after = found.iter().find(|&&s| s > at("2026-06-01T10:00:00Z"));
    assert_eq!(before.copied().max(), Some(at("2026-06-01T08:45:00Z")));
    assert_eq!(after, Some(&at("2026-06-01T11:15:00Z")));
}

/// Spec §6.2 rule 3: before a booking the buffer of today counts; after it, the longer of
/// today's buffer and the one the booking was made with.
#[test]
fn a_booking_keeps_the_longer_buffer_after_it_and_todays_before_it() {
    let around = |today: u16, held: i64| {
        let mut calendar = calendar("Etc/UTC", every_day(&[(0, 24 * 60)]));
        calendar.buffer_minutes = today;
        calendar.booked = vec![booked("2026-06-01T10:00:00Z", "2026-06-01T11:00:00Z", held)];
        starts(&query(
            "2026-06-01T08:00:00Z",
            "2026-06-01T13:00:00Z",
            calendar,
        ))
    };
    let bounds = |found: &[Timestamp], last_before: &str, first_after: &str| {
        let last_before = at(last_before);
        let first_after = at(first_after);
        assert!(found.contains(&last_before));
        assert!(found.contains(&first_after));
        assert!(
            !found
                .iter()
                .any(|&start| start > last_before && start < first_after)
        );
    };
    // Unchanged.
    bounds(
        &around(30, 30),
        "2026-06-01T08:30:00Z",
        "2026-06-01T11:30:00Z",
    );
    // Raised since the booking.
    bounds(
        &around(30, 0),
        "2026-06-01T08:30:00Z",
        "2026-06-01T11:30:00Z",
    );
    // Lowered since the booking.
    bounds(
        &around(15, 45),
        "2026-06-01T08:45:00Z",
        "2026-06-01T11:45:00Z",
    );
}

#[test]
fn midnight_joins_two_days_of_working_hours() {
    let found = starts(&query(
        "2026-06-01T23:00:00Z",
        "2026-06-02T00:00:00Z",
        calendar("Etc/UTC", every_day(&[(0, 60), (23 * 60, 24 * 60)])),
    ));
    assert_eq!(found.len(), 4);
}

#[test]
fn the_notice_and_the_window_bound_the_starts() {
    let mut query = query(
        "2026-06-01T08:05:00Z",
        "2026-06-01T12:00:00Z",
        calendar("Etc/UTC", every_day(&[(0, 24 * 60)])),
    );
    query.not_before = at("2026-06-01T11:01:00Z");
    assert_eq!(
        texts(&starts(&query)),
        [
            "2026-06-01T11:15:00Z",
            "2026-06-01T11:30:00Z",
            "2026-06-01T11:45:00Z"
        ]
    );
}

#[test]
fn each_interviewer_is_answered_on_their_own_in_the_order_asked() {
    let first = calendar("Etc/UTC", every_day(&[(9 * 60, 10 * 60)]));
    let mut second = calendar("Asia/Kathmandu", every_day(&[(9 * 60, 10 * 60)]));
    second.interviewer = UserId::from_uuid(Uuid::from_u128(2));
    let mut query = query("2026-06-01T00:00:00Z", "2026-06-02T00:00:00Z", first);
    query.interviewers.push(second);
    let found = solve(&query);
    assert_eq!(found, solve_brute_force(&query));
    assert_eq!(found[0].starts, [at("2026-06-01T09:00:00Z")]);
    assert_eq!(found[1].starts, [at("2026-06-01T03:15:00Z")]);
    assert_eq!(found[1].interviewer, query.interviewers[1].interviewer);
}

#[test]
fn the_table_holds_every_transition_of_the_nine_zones() {
    assert_eq!(TRANSITIONS.map(|(zone, _)| zone), ZONES);
    for (name, expected) in TRANSITIONS {
        let zone = tz::zone(name).unwrap();
        let offset = |instant: Timestamp| {
            let wall = zone.wall_clock(instant);
            jiff::tz::Offset::UTC
                .to_timestamp(wall)
                .unwrap()
                .as_second()
                - instant.as_second()
        };
        let mut found = Vec::new();
        let mut instant = at("2026-01-01T00:00:00Z");
        let mut previous = offset(instant);
        while instant < at("2028-01-01T00:00:00Z") {
            instant = shifted(instant, 15);
            let now = offset(instant);
            if now != previous {
                found.push(instant.to_string());
                previous = now;
            }
        }
        assert_eq!(found, expected, "{name}");
    }
}

#[test]
fn solve_equals_the_brute_force_around_every_transition() {
    // Zones without a transition are checked at the same instants: nothing may shift there.
    let instants: Vec<Timestamp> = TRANSITIONS
        .iter()
        .flat_map(|(_, instants)| instants.iter().map(|text| at(text)))
        .collect();
    for (name, own) in TRANSITIONS {
        let own: Vec<Timestamp> = own.iter().map(|text| at(text)).collect();
        let table = if own.is_empty() { &instants } else { &own };
        for &transition in table {
            for hours in [(0, 240), (60, 180), (22 * 60, 24 * 60)] {
                for duration_minutes in [30, 60] {
                    let mut calendar = calendar(name, every_day(&[hours]));
                    // Two bookings on each side of the change.
                    calendar.booked = [-1500, -75, 30, 1440]
                        .iter()
                        .map(|&minutes| {
                            let start = shifted(transition, minutes);
                            BookedInterview {
                                start,
                                end: shifted(start, 30),
                                blocked: Interval {
                                    start,
                                    end: shifted(start, 45),
                                },
                            }
                        })
                        .collect();
                    calendar.busy = vec![Interval {
                        start: shifted(transition, -1455),
                        end: shifted(transition, -1435),
                    }];
                    // The window is cut where a candidate in another zone would cut it.
                    let query = AvailabilityQuery {
                        from: shifted(transition, -2 * 1440 - 330),
                        to: shifted(transition, 2 * 1440 - 330),
                        duration_minutes,
                        not_before: shifted(transition, -2 * 1440),
                        interviewers: vec![calendar],
                    };
                    assert_eq!(
                        solve(&query),
                        solve_brute_force(&query),
                        "{name} at {transition}, hours {hours:?}, {duration_minutes} minutes"
                    );
                }
            }
        }
    }
}

#[test]
fn a_zone_without_daylight_saving_offers_the_same_local_times_every_day() {
    for name in ["America/Sao_Paulo", "Asia/Kolkata", "Asia/Kathmandu"] {
        let query = query(
            "2026-03-05T12:00:00Z",
            "2026-03-12T12:00:00Z",
            calendar(name, every_day(&[(60, 180)])),
        );
        let local = local_times(&query, &starts(&query));
        let day = &local[..5];
        assert!(
            local.chunks(5).all(|chunk| chunk == day),
            "{name}: {local:?}"
        );
    }
}

/// Minutes from the start of the window, so busy times fall around it.
#[derive(Debug, Clone)]
struct Raw {
    zone: usize,
    hours: Vec<Vec<(u16, u16)>>,
    buffer: u16,
    daily_cap: u16,
    busy: Vec<(i64, i64)>,
    booked: Vec<(i64, i64, i64)>,
}

/// Up to three intervals a day, on quarter hours, sorted and disjoint.
fn day_hours() -> impl Strategy<Value = Vec<(u16, u16)>> {
    prop::collection::btree_set(0u16..=96, 0..=6).prop_map(|marks| {
        let marks: Vec<u16> = marks.into_iter().map(|mark| mark * 15).collect();
        marks
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| (pair[0], pair[1]))
            .collect()
    })
}

fn raw(window_minutes: i64) -> impl Strategy<Value = Raw> {
    let at = -1440..window_minutes + 1440;
    let cap = prop_oneof![1u16..=3, 1u16..=20];
    (
        0..ZONES.len(),
        prop::collection::vec(day_hours(), 7),
        (0u16..=24).prop_map(|steps| steps * 5),
        cap,
        prop::collection::vec((at.clone(), 1i64..600), 0..=40),
        prop::collection::vec((at, 15i64..=240, 0i64..=120), 0..=20),
    )
        .prop_map(|(zone, hours, buffer, daily_cap, busy, booked)| Raw {
            zone,
            hours,
            buffer,
            daily_cap,
            busy,
            booked,
        })
}

/// A window of up to 21 days, half of them opened shortly before a transition.
fn window() -> impl Strategy<Value = (Timestamp, i64)> {
    let instants: Vec<Timestamp> = TRANSITIONS
        .iter()
        .flat_map(|(_, instants)| instants.iter().map(|text| at(text)))
        .collect();
    let from = prop_oneof![
        (prop::sample::select(instants), -3000i64..300)
            .prop_map(|(instant, minutes)| shifted(instant, minutes)),
        (0i64..2 * 365 * 1440).prop_map(|minutes| shifted(at("2026-01-01T00:00:00Z"), minutes)),
    ];
    let length = prop_oneof![4 => 60i64..4 * 1440, 1 => 60i64..=21 * 1440];
    (from, length)
}

fn any_query() -> impl Strategy<Value = AvailabilityQuery> {
    window().prop_flat_map(|(from, length)| {
        (
            1u16..=16,
            0i64..1440,
            prop::collection::vec(raw(length), 1..=2),
        )
            .prop_map(move |(quarters, notice, raws)| AvailabilityQuery {
                from,
                to: shifted(from, length),
                duration_minutes: quarters * 15,
                not_before: shifted(from, notice - 720),
                interviewers: raws.iter().map(|raw| built(raw, from)).collect(),
            })
    })
}

fn built(raw: &Raw, from: Timestamp) -> InterviewerCalendar {
    let days: [Vec<DayInterval>; 7] = std::array::from_fn(|day| {
        raw.hours[day]
            .iter()
            .map(|&(start, end)| DayInterval::new(start, end).unwrap())
            .collect()
    });
    let mut calendar = calendar(ZONES[raw.zone], WeeklyHours::new(days));
    calendar.buffer_minutes = raw.buffer;
    calendar.daily_cap = raw.daily_cap;
    calendar.busy = raw
        .busy
        .iter()
        .map(|&(start, length)| Interval {
            start: shifted(from, start),
            end: shifted(from, start + length),
        })
        .collect();
    calendar.booked = raw
        .booked
        .iter()
        .map(|&(start, length, buffer)| BookedInterview {
            start: shifted(from, start),
            end: shifted(from, start + length),
            blocked: Interval {
                start: shifted(from, start),
                end: shifted(from, start + length + buffer),
            },
        })
        .collect();
    calendar
}

fn intersects(start: Timestamp, end: Timestamp, other: (Timestamp, Timestamp)) -> bool {
    start.max(other.0) < end.min(other.1)
}

proptest! {
    #[test]
    fn solve_equals_the_brute_force(query in any_query()) {
        prop_assert_eq!(solve(&query), solve_brute_force(&query));
    }

    #[test]
    fn every_slot_satisfies_every_rule(query in any_query()) {
        let solved = solve(&query);
        prop_assert_eq!(&solved, &solve(&query), "deterministic");
        prop_assert_eq!(solved.len(), query.interviewers.len());
        for (calendar, slots) in query.interviewers.iter().zip(&solved) {
            prop_assert!(slots.starts.windows(2).all(|pair| pair[0] < pair[1]));
            let buffer = i64::from(calendar.buffer_minutes);
            let zone = &calendar.time_zone;
            for &start in &slots.starts {
                let end = shifted(start, i64::from(query.duration_minutes));
                prop_assert_eq!(start.as_nanosecond() % 900_000_000_000, 0);
                prop_assert!(start >= query.from && start >= query.not_before && start < query.to);
                for busy in &calendar.busy {
                    let widened = (shifted(busy.start, -buffer), shifted(busy.end, buffer));
                    prop_assert!(!intersects(start, end, widened));
                }
                for event in &calendar.booked {
                    let blocked = (event.blocked.start, event.blocked.end);
                    prop_assert!(!intersects(start, shifted(end, buffer), blocked));
                    let around = (shifted(event.start, -buffer), shifted(event.end, buffer));
                    prop_assert!(!intersects(start, end, around));
                }
                let date = zone.wall_clock(start).date();
                let taken = calendar
                    .booked
                    .iter()
                    .filter(|event| zone.wall_clock(event.start).date() == date)
                    .count();
                prop_assert!(taken < usize::from(calendar.daily_cap));
                for minute in 0..i64::from(query.duration_minutes) {
                    let wall = zone.wall_clock(shifted(start, minute));
                    let of_day = i32::from(wall.hour()) * 60 + i32::from(wall.minute());
                    let weekday = wall.date().weekday().to_monday_zero_offset();
                    prop_assert!(calendar.weekly_hours.on(weekday.unsigned_abs().into()).iter()
                        .any(|hours| i32::from(hours.start_minute()) <= of_day
                            && of_day < i32::from(hours.end_minute())));
                }
            }
        }
    }

    #[test]
    fn a_busy_interval_never_adds_a_slot(
        query in any_query(),
        start in -1440i64..5 * 1440,
        length in 1i64..600,
    ) {
        let mut busier = query.clone();
        for calendar in &mut busier.interviewers {
            calendar.busy.push(Interval {
                start: shifted(query.from, start),
                end: shifted(query.from, start + length),
            });
        }
        for (less, more) in solve(&busier).iter().zip(solve(&query)) {
            prop_assert!(less.starts.iter().all(|slot| more.starts.contains(slot)));
        }
    }

    #[test]
    fn an_empty_calendar_with_a_higher_cap_never_removes_a_slot(query in any_query()) {
        let mut free = query.clone();
        for calendar in &mut free.interviewers {
            calendar.busy.clear();
            calendar.booked.clear();
            calendar.daily_cap = 20;
        }
        for (before, after) in solve(&query).iter().zip(solve(&free)) {
            prop_assert!(before.starts.iter().all(|slot| after.starts.contains(slot)));
        }
    }
}
