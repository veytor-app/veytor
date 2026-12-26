//! The period of a dashboard: two inclusive UTC dates (spec §6.1).

use jiff::civil::{Date, date};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};

/// The longest period, in days.
const MAX_DAYS: i32 = 366;
/// The default period, in days, ending today.
const DEFAULT_DAYS: i32 = 90;

/// A validated period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    pub from: Date,
    pub to: Date,
}

/// `from` after `to`, a period longer than 366 days, or a date before 2000-01-01 or more than
/// one day after today (UTC): `422 analytics-period-invalid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid analytics period")]
pub struct InvalidPeriod;

impl Period {
    /// The period of a request made at `now`; a missing `to` is today, and a missing `from`
    /// makes the period 90 days long.
    pub fn resolve(
        from: Option<Date>,
        to: Option<Date>,
        now: Timestamp,
    ) -> Result<Self, InvalidPeriod> {
        let today = now.to_zoned(TimeZone::UTC).date();
        let to = to.unwrap_or(today);
        let from = match from {
            Some(from) => from,
            None => to
                .checked_sub((DEFAULT_DAYS - 1).days())
                .map_err(|_| InvalidPeriod)?,
        };
        let earliest = date(2000, 1, 1);
        let latest = today.tomorrow().map_err(|_| InvalidPeriod)?;
        if from > to || from < earliest || to > latest {
            return Err(InvalidPeriod);
        }
        let period = Self { from, to };
        if period.end() > period.from_instant() + (MAX_DAYS * 24).hours() {
            return Err(InvalidPeriod);
        }
        Ok(period)
    }

    /// The first instant of the period.
    pub fn from_instant(&self) -> Timestamp {
        midnight(self.from)
    }

    /// The first instant after the period.
    pub fn end(&self) -> Timestamp {
        midnight(self.to) + 24.hours()
    }
}

/// Midnight UTC of a date.
pub(crate) fn midnight(day: Date) -> Timestamp {
    day.to_zoned(TimeZone::UTC)
        .expect("a date between the years 1 and 9999 has a UTC midnight")
        .timestamp()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Timestamp {
        "2026-06-15T23:30:00Z".parse().unwrap()
    }

    fn resolve(from: &str, to: &str) -> Result<Period, InvalidPeriod> {
        Period::resolve(
            Some(from.parse().unwrap()),
            Some(to.parse().unwrap()),
            now(),
        )
    }

    #[test]
    fn defaults_to_the_last_90_days_ending_today() {
        let period = Period::resolve(None, None, now()).unwrap();
        assert_eq!(period.to, date(2026, 6, 15));
        assert_eq!(period.from, date(2026, 3, 18));
        assert_eq!(period.end(), "2026-06-16T00:00:00Z".parse().unwrap());
    }

    #[test]
    fn accepts_366_days_and_tomorrow_and_no_more() {
        assert!(resolve("2023-06-16", "2024-06-15").is_ok());
        assert!(resolve("2023-06-15", "2024-06-15").is_err());
        assert!(resolve("2026-06-16", "2026-06-16").is_ok());
        assert!(resolve("2026-06-16", "2026-06-17").is_err());
        assert!(resolve("2026-06-02", "2026-06-01").is_err());
        assert!(resolve("1999-12-31", "2000-01-02").is_err());
        assert!(resolve("2000-01-01", "2000-01-01").is_ok());
    }
}
