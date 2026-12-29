use std::collections::{BTreeMap, BTreeSet};

use jiff::civil::{Weekday, date};
use proptest::prelude::*;

use super::*;
use crate::country_packs::{CountryCode, CountryPackRegistry};
use crate::scheduling::tz::zone;

/// The committed holiday vectors of every pack: the dates of each country's official source.
const VECTORS: [(&str, &str); 4] = [
    (
        "us",
        include_str!("../../country_packs/us/outreach/holiday_vectors.tsv"),
    ),
    (
        "br",
        include_str!("../../country_packs/br/outreach/holiday_vectors.tsv"),
    ),
    (
        "eu",
        include_str!("../../country_packs/eu/outreach/holiday_vectors.tsv"),
    ),
    (
        "generic",
        include_str!("../../country_packs/generic/outreach/holiday_vectors.tsv"),
    ),
];

fn country(code: &str) -> CountryCode {
    CountryCode::parse(code).expect(code)
}

fn calendar(code: &str) -> &'static BusinessCalendar {
    CountryPackRegistry::business_calendar(country(code))
}

fn at(text: &str) -> Timestamp {
    text.parse().expect(text)
}

fn next(earliest: &str, zone_name: &str, code: &str) -> Timestamp {
    next_send_time(at(earliest), &zone(zone_name).unwrap(), calendar(code))
}

fn vectors() -> BTreeMap<CountryCode, BTreeSet<Date>> {
    let mut vectors: BTreeMap<CountryCode, BTreeSet<Date>> = BTreeMap::new();
    for (pack, text) in VECTORS {
        for line in text
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let mut columns = line.split('\t');
            let code = country(columns.next().unwrap());
            let day: Date = columns.next().unwrap().parse().unwrap();
            assert_eq!(CountryPackRegistry::for_country(code).id().as_str(), pack);
            vectors.entry(code).or_default().insert(day);
        }
    }
    vectors
}

/// Spec §9 S2 criterion 2, in both directions: every official holiday is closed, and every closed
/// weekday of 2026 to 2030 is an official holiday.
#[test]
fn the_rules_give_exactly_the_official_holidays() {
    let vectors = vectors();
    assert_eq!(
        vectors.len(),
        29,
        "the US, Brazil, and the 27 member states"
    );
    let mut wrong = Vec::new();
    for code in CountryCode::all() {
        let none = BTreeSet::new();
        let holidays = vectors.get(&code).unwrap_or(&none);
        let calendar = CountryPackRegistry::business_calendar(code);
        let mut day = date(2026, 1, 1);
        while day.year() <= 2030 {
            let weekend = matches!(day.weekday(), Weekday::Saturday | Weekday::Sunday);
            let expected = !weekend && !holidays.contains(&day);
            if calendar.is_business_day(day) != expected {
                wrong.push(format!("{code} {day}: business day must be {expected}"));
            }
            day = day.tomorrow().unwrap();
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn the_named_holidays_of_the_spec() {
    let closed = |code, day| !calendar(code).is_business_day(day);
    // Independence Day 2026, a Saturday, observed on the Friday.
    assert!(closed("US", date(2026, 7, 3)));
    assert!(closed("BR", date(2027, 2, 9)));
    assert!(closed("DE", date(2027, 3, 26)));
    assert!(closed("PT", date(2026, 6, 10)));
    assert!(!closed("DE", date(2026, 6, 10)));
    // New Year's Day 2028, a Saturday, is observed in the year before.
    assert!(closed("US", date(2027, 12, 31)));
    // Rules hold past the vectors.
    assert!(closed("US", date(2099, 12, 25)));
}

#[test]
fn the_result_is_the_first_instant_of_the_window_to_the_microsecond() {
    let zone_name = "America/Sao_Paulo";
    let opens = at("2026-03-10T12:00:00Z");
    assert_eq!(next("2026-03-10T11:59:59.999999Z", zone_name, "BR"), opens);
    assert_eq!(next("2026-03-10T12:00:00Z", zone_name, "BR"), opens);
    let last = "2026-03-10T19:59:59.999999Z";
    assert_eq!(next(last, zone_name, "BR"), at(last));
    assert_eq!(
        next("2026-03-10T20:00:00Z", zone_name, "BR"),
        at("2026-03-11T12:00:00Z")
    );
}

/// The US observed shift across a year end: Friday December 31, 2027 is closed.
#[test]
fn an_observed_new_year_closes_the_last_day_of_the_year_before() {
    assert_eq!(
        next("2027-12-30T22:00:00Z", "America/New_York", "US"),
        at("2028-01-03T14:00:00Z")
    );
}

#[test]
fn daylight_saving_time_moves_the_window_with_the_clock() {
    // Due on the Friday evening before the clocks spring forward.
    assert_eq!(
        next("2026-03-06T23:00:00Z", "America/New_York", "US"),
        at("2026-03-09T13:00:00Z")
    );
    assert_eq!(
        next("2026-03-27T17:00:00Z", "Europe/Berlin", "DE"),
        at("2026-03-30T07:00:00Z")
    );
    // Due in the repeated hour of the night the clocks fall back.
    assert_eq!(
        next("2026-11-01T06:30:00Z", "America/New_York", "US"),
        at("2026-11-02T14:00:00Z")
    );
    assert_eq!(
        next("2026-10-25T01:30:00Z", "Europe/Berlin", "DE"),
        at("2026-10-26T08:00:00Z")
    );
    // The control: Sao Paulo has no daylight saving time today. Monday, November 2 is a holiday.
    assert_eq!(
        next("2026-11-01T06:30:00Z", "America/Sao_Paulo", "BR"),
        at("2026-11-03T12:00:00Z")
    );
    assert_eq!(
        next("2026-03-06T23:00:00Z", "America/Sao_Paulo", "BR"),
        at("2026-03-09T12:00:00Z")
    );
}

#[test]
fn every_country_has_a_default_zone_of_the_database() {
    for code in CountryCode::all() {
        let name = CountryPackRegistry::default_time_zone(code);
        assert_eq!(zone(name).map(|zone| zone.name()), Ok(name), "{code}");
    }
    let rows = include_str!("../../country_packs/country_timezones.tsv")
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .count();
    assert_eq!(rows, 249);
}

/// Whether the clock of `zone` shows a time inside the window of a business day at `instant`:
/// the definition of §6.3, read from the wall clock alone.
fn inside(instant: Timestamp, zone: &Zone, calendar: &BusinessCalendar) -> bool {
    let local = zone.wall_clock(instant);
    (OPENS..CLOSES).contains(&local.time()) && calendar.is_business_day(local.date())
}

fn check(earliest: Timestamp, zone: &Zone, code: CountryCode, vectors: Option<&BTreeSet<Date>>) {
    let calendar = CountryPackRegistry::business_calendar(code);
    let result = next_send_time(earliest, zone, calendar);
    let context = format!("{earliest} {} {code} -> {result}", zone.name());
    assert!(result >= earliest, "{context}");
    assert!(inside(result, zone, calendar), "{context}");
    assert_eq!(next_send_time(result, zone, calendar), result, "{context}");
    let day = zone.wall_clock(result).date();
    assert!(vectors.is_none_or(|days| !days.contains(&day)), "{context}");
    // No instant before the result is inside: the one just before it, and every quarter hour
    // since `earliest`. Offsets and the window's bounds are whole quarter hours since 2000,
    // so a window cannot fall between two probes.
    if result > earliest {
        let before = Timestamp::from_microsecond(result.as_microsecond() - 1).unwrap();
        assert!(!inside(before, zone, calendar), "{context}");
        let mut probe = earliest;
        while probe < result {
            assert!(!inside(probe, zone, calendar), "{context}: {probe}");
            probe = Timestamp::from_second(probe.as_second() + 15 * 60).unwrap();
        }
    }
}

/// 2000-01-01 to 2101-01-01, in microseconds since the Unix epoch.
const RANGE: std::ops::Range<i64> = 946_684_800_000_000..4_133_980_800_000_000;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(8))]

    #[test]
    fn every_zone_gives_the_first_instant_of_the_window(
        micros in RANGE,
        first_country in 0usize..249,
    ) {
        let earliest = Timestamp::from_microsecond(micros).unwrap();
        let countries: Vec<CountryCode> = CountryCode::all().collect();
        let vectors = vectors();
        for (index, name) in jiff_tzdb::available().enumerate() {
            let code = countries[(first_country + index) % countries.len()];
            check(earliest, &zone(name).unwrap(), code, vectors.get(&code));
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    #[test]
    fn every_country_gives_the_first_instant_of_the_window(micros in RANGE) {
        let earliest = Timestamp::from_microsecond(micros).unwrap();
        let vectors = vectors();
        for code in CountryCode::all() {
            let zone = zone(CountryPackRegistry::default_time_zone(code)).unwrap();
            check(earliest, &zone, code, vectors.get(&code));
        }
    }

    /// Arbitrary instants rarely fall near a holiday, so these start on the eve of each one.
    #[test]
    fn no_result_falls_on_an_official_holiday(seconds in 0i64..86_400) {
        for (code, days) in vectors() {
            let zone = zone(CountryPackRegistry::default_time_zone(code)).unwrap();
            for &day in &days {
                let eve = day.yesterday().unwrap().to_datetime(Time::midnight());
                let eve = eve.to_zoned(TimeZone::UTC).unwrap().timestamp().as_second();
                let earliest = Timestamp::from_second(eve + seconds).unwrap();
                let result = next_send_time(earliest, &zone, calendar(code.as_str()));
                prop_assert!(!days.contains(&zone.wall_clock(result).date()), "{code} {day}");
            }
        }
    }
}
