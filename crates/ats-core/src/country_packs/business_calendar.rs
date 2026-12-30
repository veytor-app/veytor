//! The business days of a country (outbound sourcing spec §6.3, ADR 0017 B4): Monday to Friday,
//! without the public holidays that the pack's `outreach/holidays.tsv` states as rules.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Span;
use jiff::civil::{Date, Weekday};

use super::CountryCode;

/// A date of a year, as a holiday rule states it.
#[derive(Debug, Clone, Copy)]
enum Day {
    Fixed {
        month: i8,
        day: i8,
    },
    /// The `n`th `weekday` of a month; -1 is the last.
    Nth {
        n: i8,
        weekday: Weekday,
        month: i8,
    },
    /// Days from Western Easter Sunday.
    Easter(i64),
    /// Days from Orthodox Easter Sunday.
    OrthodoxEaster(i64),
    /// The first of the month when it is a Friday, else the first Monday.
    FirstMondayOrFridayFirst {
        month: i8,
    },
    /// One date that the law added once.
    Once(Date),
}

impl Day {
    fn in_year(self, year: i16) -> Option<Date> {
        match self {
            Self::Fixed { month, day } => Date::new(year, month, day).ok(),
            Self::Nth { n, weekday, month } => Date::new(year, month, 1)
                .ok()?
                .nth_weekday_of_month(n, weekday)
                .ok(),
            Self::Easter(offset) => add_days(western_easter(year)?, offset),
            Self::OrthodoxEaster(offset) => add_days(orthodox_easter(year)?, offset),
            Self::FirstMondayOrFridayFirst { month } => {
                let first = Date::new(year, month, 1).ok()?;
                if first.weekday() == Weekday::Friday {
                    Some(first)
                } else {
                    first.nth_weekday_of_month(1, Weekday::Monday).ok()
                }
            }
            Self::Once(date) => (date.year() == year).then_some(date),
        }
    }
}

/// What a holiday on a weekend day moves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shift {
    None,
    /// United States: a Saturday holiday is observed on the Friday, a Sunday one on the Monday.
    UsObserved,
    /// The first following day that is neither a weekend day nor a holiday is also closed.
    NextWorkday,
}

#[derive(Debug, Clone, Copy)]
struct Rule {
    day: Day,
    shift: Shift,
    except: Option<i16>,
}

/// The working week and the public holidays of one country. The rules cover every year.
#[derive(Debug, Default)]
pub struct BusinessCalendar {
    rules: Vec<Rule>,
}

impl BusinessCalendar {
    /// Whether `date` is neither a Saturday, a Sunday, nor a public holiday.
    pub fn is_business_day(&self, date: Date) -> bool {
        // A shift moves a holiday at most a few days, so it can leave its year by one.
        !is_weekend(date)
            && (-1..=1).all(|delta| !self.holidays(date.year() + delta).contains(&date))
    }

    /// The holidays that the rules of `year` give, with the days they move to.
    fn holidays(&self, year: i16) -> BTreeSet<Date> {
        let mut days = BTreeSet::new();
        let mut moved = Vec::new();
        for rule in self.rules.iter().filter(|rule| rule.except != Some(year)) {
            let Some(date) = rule.day.in_year(year) else {
                continue;
            };
            days.insert(date);
            match (rule.shift, date.weekday()) {
                (Shift::UsObserved, Weekday::Saturday) => days.extend(date.yesterday().ok()),
                (Shift::UsObserved, Weekday::Sunday) => days.extend(date.tomorrow().ok()),
                (Shift::NextWorkday, _) if is_weekend(date) => moved.push(date),
                _ => {}
            }
        }
        // After every holiday of the year is known, one further day for each moved one.
        moved.sort_unstable();
        for date in moved {
            let mut next = date.tomorrow();
            while let Ok(day) = next {
                if !is_weekend(day) && days.insert(day) {
                    break;
                }
                next = day.tomorrow();
            }
        }
        days
    }
}

/// The calendar of a country with no holidays: weekends only.
pub(super) static NO_HOLIDAYS: BusinessCalendar = BusinessCalendar { rules: Vec::new() };

fn is_weekend(date: Date) -> bool {
    matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

fn add_days(date: Date, days: i64) -> Option<Date> {
    date.checked_add(Span::new().days(days)).ok()
}

/// Gregorian computus (the anonymous algorithm of Meeus).
fn western_easter(year: i16) -> Option<Date> {
    let y = i32::from(year);
    let a = y % 19;
    let (b, c) = (y / 100, y % 100);
    let h = (19 * a + b - b / 4 - (b - (b + 8) / 25 + 1) / 3 + 15) % 30;
    let l = (32 + 2 * (b % 4) + 2 * (c / 4) - h - c % 4) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let n = h + l - 7 * m + 114;
    Date::new(
        year,
        i8::try_from(n / 31).ok()?,
        i8::try_from(n % 31 + 1).ok()?,
    )
    .ok()
}

/// Julian computus, written as a Gregorian date.
fn orthodox_easter(year: i16) -> Option<Date> {
    let y = i32::from(year);
    let d = (19 * (y % 19) + 15) % 30;
    let e = (2 * (y % 4) + 4 * (y % 7) - d + 34) % 7;
    let n = d + e + 114;
    let julian = Date::new(
        year,
        i8::try_from(n / 31).ok()?,
        i8::try_from(n % 31 + 1).ok()?,
    )
    .ok()?;
    // The days between the two calendars after February of `year`.
    add_days(julian, i64::from(y / 100 - y / 400 - 2))
}

/// Parses a pack's `outreach/holidays.tsv`: the calendar of every country of `countries`, empty
/// for one without a line.
///
/// # Panics
///
/// On a malformed line or a country that is not the pack's: the file is committed with the build.
pub(crate) fn parse(
    file: &str,
    text: &str,
    countries: &[CountryCode],
) -> BTreeMap<CountryCode, BusinessCalendar> {
    let mut calendars: BTreeMap<CountryCode, BusinessCalendar> = countries
        .iter()
        .map(|&country| (country, BusinessCalendar::default()))
        .collect();
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (country, rule) =
            parse_line(line).unwrap_or_else(|| panic!("{file}: malformed line {line:?}"));
        calendars
            .get_mut(&country)
            .unwrap_or_else(|| panic!("{file}: {country} is not a country of the pack"))
            .rules
            .push(rule);
    }
    calendars
}

fn parse_line(line: &str) -> Option<(CountryCode, Rule)> {
    let mut columns = line.split('\t');
    let country = CountryCode::parse(columns.next()?)?;
    let mut rule = columns.next()?;
    let shift = match columns.next()? {
        "-" => Shift::None,
        "us_observed" => Shift::UsObserved,
        "next_workday" => Shift::NextWorkday,
        _ => return None,
    };
    if columns.next().is_some() {
        return None;
    }
    let mut except = None;
    if let Some((before, year)) = rule.split_once(" except ") {
        (rule, except) = (before, Some(year.parse().ok()?));
    }
    let words: Vec<&str> = rule.split(' ').collect();
    let day = match words.as_slice() {
        ["fixed", date] => {
            let (month, day) = date.split_once('-')?;
            let (month, day) = (month.parse().ok()?, day.parse().ok()?);
            // A leap year accepts every date a rule may name.
            Date::new(2000, month, day).ok()?;
            Day::Fixed { month, day }
        }
        ["nth", n, weekday, month] => Day::Nth {
            n: n.parse().ok().filter(|n| matches!(n, -1 | 1..=4))?,
            weekday: match *weekday {
                "monday" => Weekday::Monday,
                "thursday" => Weekday::Thursday,
                "sunday" => Weekday::Sunday,
                _ => return None,
            },
            month: month.parse().ok().filter(|m| (1..=12).contains(m))?,
        },
        ["easter", offset] => Day::Easter(offset.parse().ok()?),
        ["orthodox_easter", offset] => Day::OrthodoxEaster(offset.parse().ok()?),
        ["first_monday_or_friday_first", month] => Day::FirstMondayOrFridayFirst {
            month: month.parse().ok().filter(|m| (1..=12).contains(m))?,
        },
        ["once", date] => Day::Once(date.parse().ok()?),
        _ => return None,
    };
    Some((country, Rule { day, shift, except }))
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    #[test]
    fn easter_sundays_match_the_published_tables() {
        for (year, western, orthodox) in [
            (2024, date(2024, 3, 31), date(2024, 5, 5)),
            (2025, date(2025, 4, 20), date(2025, 4, 20)),
            (2026, date(2026, 4, 5), date(2026, 4, 12)),
            (2027, date(2027, 3, 28), date(2027, 5, 2)),
            (2038, date(2038, 4, 25), date(2038, 4, 25)),
            (2100, date(2100, 3, 28), date(2100, 5, 2)),
        ] {
            assert_eq!(western_easter(year), Some(western), "{year}");
            assert_eq!(orthodox_easter(year), Some(orthodox), "{year}");
        }
    }

    #[test]
    fn malformed_lines_are_refused() {
        for line in [
            "US\tfixed 02-30\t-",
            "US\tfixed 01-01",
            "US\tfixed 01-01\tlater",
            "US\tnth 5 monday 1\t-",
            "US\tnth 1 monday 13\t-",
            "US\teaster\t-",
            "ZZ\tfixed 01-01\t-",
            "US\tfixed 01-01\t-\textra",
        ] {
            assert!(parse_line(line).is_none(), "{line:?}");
        }
    }
}
