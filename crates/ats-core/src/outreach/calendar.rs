//! When a step of a sequence may go (spec §6.3): inside the recipient's business hours.

use jiff::Timestamp;
use jiff::civil::{Date, Time, time};
use jiff::tz::TimeZone;

use crate::country_packs::BusinessCalendar;
use crate::scheduling::tz::Zone;

/// The business window, `[09:00, 17:00)` in the recipient's local time.
const OPENS: Time = time(9, 0, 0, 0);
const CLOSES: Time = time(17, 0, 0, 0);

/// Further than any offset from UTC, in seconds.
const OFFSET_BOUND: i64 = 2 * 86_400;

/// The first instant at or after `earliest` whose local time in `zone` is in the business window,
/// on a business day of `calendar`. [`Timestamp::MAX`] when the supported dates hold none.
pub fn next_send_time(earliest: Timestamp, zone: &Zone, calendar: &BusinessCalendar) -> Timestamp {
    // From the day before: a clock set back across midnight shows that date again.
    let today = zone.wall_clock(earliest).date();
    let mut date = today.yesterday().unwrap_or(today);
    loop {
        if calendar.is_business_day(date)
            && let Some(instant) = first_in_window(earliest, zone, date)
        {
            return instant;
        }
        match date.tomorrow() {
            Ok(next) => date = next,
            Err(_) => return Timestamp::MAX,
        }
    }
}

/// The first instant at or after `earliest` that the zone's clock shows inside the window of
/// `date`.
fn first_in_window(earliest: Timestamp, zone: &Zone, date: Date) -> Option<Timestamp> {
    // The window's bounds as if the zone were UTC; subtracting an offset gives the instants.
    let as_utc = |at: Time| {
        date.to_datetime(at)
            .to_zoned(TimeZone::UTC)
            .ok()
            .map(|zoned| zoned.timestamp().as_second())
    };
    let (opens, closes) = (as_utc(OPENS)?, as_utc(CLOSES)?);
    zone.offset_spans(opens - OFFSET_BOUND, closes + OFFSET_BOUND)
        .into_iter()
        .find_map(|span| {
            let start = span.start.max(opens - span.offset);
            let end = span.end.min(closes - span.offset);
            let start = Timestamp::from_second(start).ok()?.max(earliest);
            (start < Timestamp::from_second(end).ok()?).then_some(start)
        })
}

#[cfg(test)]
mod tests;
