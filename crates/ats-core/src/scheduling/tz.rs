//! Time zones for scheduling: the only module that turns a name into a zone (ADR 0023 A3).
//!
//! The zones come from the database compiled into the binary, never from the files of the host,
//! so every installation of one version offers the same slots.

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;

/// The version of the time zone database this build holds, pinned through `jiff-tzdb`.
pub const DATABASE_VERSION: &str = "2026f";

/// Two changes of one zone's offset are always further apart than this.
const PROBE_SECONDS: i64 = 6 * 60 * 60;

/// A zone of the pinned database.
#[derive(Debug, Clone)]
pub struct Zone {
    name: &'static str,
    zone: TimeZone,
}

/// The name is not a zone of the pinned database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the time zone is not known")]
pub struct UnknownTimeZone;

impl UnknownTimeZone {
    /// The stable code of this failure.
    pub fn code(self) -> &'static str {
        "scheduling.time_zone_unknown"
    }
}

/// The zone with this IANA name, whatever its letter case.
pub fn zone(name: &str) -> Result<Zone, UnknownTimeZone> {
    let (name, data) = jiff_tzdb::get(name).ok_or(UnknownTimeZone)?;
    let zone = TimeZone::tzif(name, data).map_err(|_| UnknownTimeZone)?;
    Ok(Zone { name, zone })
}

/// A stretch of instants, in seconds since the Unix epoch, during which a zone's offset holds.
pub(crate) struct OffsetSpan {
    pub(crate) start: i64,
    pub(crate) end: i64,
    pub(crate) offset: i64,
}

impl Zone {
    /// The name as the database spells it.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The date and time a clock in this zone shows at `instant`.
    pub fn wall_clock(&self, instant: Timestamp) -> DateTime {
        self.zone.to_datetime(instant)
    }

    /// The offsets in force over `[start, end)`, in order and without a gap.
    pub(crate) fn offset_spans(&self, start: i64, end: i64) -> Vec<OffsetSpan> {
        let mut spans = Vec::new();
        let (mut span_start, mut offset) = (start, self.offset_at(start));
        let mut probed = start;
        while probed < end {
            let next = probed.saturating_add(PROBE_SECONDS).min(end);
            let next_offset = self.offset_at(next);
            if next_offset != offset {
                // The first second with the new offset.
                let (mut old, mut new) = (probed, next);
                while new - old > 1 {
                    let middle = old + (new - old) / 2;
                    if self.offset_at(middle) == offset {
                        old = middle;
                    } else {
                        new = middle;
                    }
                }
                spans.push(OffsetSpan {
                    start: span_start,
                    end: new,
                    offset,
                });
                (span_start, offset) = (new, next_offset);
            }
            probed = next;
        }
        spans.push(OffsetSpan {
            start: span_start,
            end,
            offset,
        });
        spans
    }

    fn offset_at(&self, second: i64) -> i64 {
        let second = second.clamp(Timestamp::MIN.as_second(), Timestamp::MAX.as_second());
        let instant = Timestamp::from_second(second).unwrap_or(Timestamp::UNIX_EPOCH);
        i64::from(self.zone.to_offset(instant).0.seconds())
    }
}
