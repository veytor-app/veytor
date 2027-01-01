//! The server's receipt, not client time, decides whether a write counts (ADR 0013 A2).

use ats_core::assessments::deadline::{Deadline, Status};
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;

#[test]
fn a_timed_start_fixes_the_cutoff_even_beyond_the_invitation() {
    let start: Timestamp = "2026-12-29T22:00:00Z".parse().unwrap();
    let expires = start + SignedDuration::from_secs(1);
    let deadline = Deadline::at_start(start, expires, Some(20));
    assert_eq!(deadline.at(), start + SignedDuration::from_mins(20));
    assert_eq!(deadline.cutoff(), start + SignedDuration::from_secs(1230));
    assert!(!deadline.is_late(deadline.cutoff()));
    assert!(deadline.is_late(deadline.cutoff() + SignedDuration::from_micros(1)));
    assert_eq!(Deadline::at_start(start, expires, None).at(), expires);
}

#[test]
fn only_usable_states_accept_the_link() {
    let expiry: Timestamp = "2026-12-29T22:00:00Z".parse().unwrap();
    let before = expiry - SignedDuration::from_micros(1);
    assert!(Status::Invited.accepts(before, expiry, None));
    assert!(!Status::Invited.accepts(expiry, expiry, None));
    assert!(Status::Started.accepts(expiry, expiry, None));
    for status in [Status::Submitted, Status::TimedOut] {
        let cutoff = expiry + SignedDuration::from_hours(1);
        assert!(status.accepts(
            cutoff - SignedDuration::from_micros(1),
            expiry,
            Some(expiry)
        ));
        assert!(!status.accepts(cutoff, expiry, Some(expiry)));
        assert!(status.accepts(before, expiry, Some(expiry - SignedDuration::from_hours(2))));
        assert!(!status.accepts(expiry, expiry, Some(expiry - SignedDuration::from_hours(2))));
    }
    for status in [Status::Cancelled, Status::Expired] {
        assert!(!status.accepts(before, expiry, None));
    }
}

proptest! {
    #[test]
    fn cutoff_is_inclusive_at_microsecond_precision(minutes in 1u16..=480, offset in -100i64..=100) {
        let start = Timestamp::UNIX_EPOCH;
        let deadline = Deadline::at_start(start, start, Some(minutes));
        let received = start + SignedDuration::from_micros((i64::from(minutes) * 60 + 30) * 1_000_000 + offset);
        prop_assert_eq!(deadline.is_late(received), offset > 0);
    }
}
