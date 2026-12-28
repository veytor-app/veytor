//! Interview scheduling (ATS-012, `docs/specs/interview-scheduling.md`).

pub mod availability;
pub mod booking;
pub mod calendar;
pub mod connections;
pub mod lock;
pub mod pools;
pub mod preferences;
pub mod preview;
pub mod tz;

use jiff::Timestamp;

/// A half-open span of time, `start` included and `end` excluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Interval {
    pub start: Timestamp,
    pub end: Timestamp,
}

impl Interval {
    pub fn overlaps(&self, other: &Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}
