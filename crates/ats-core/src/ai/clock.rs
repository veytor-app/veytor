//! The injectable clock. Every window boundary, `resets_at`, `retry_after`, backoff, and
//! timeout in the gateway reads time through [`Clock`], always in UTC, so tests never wait.

use std::sync::Mutex;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};

use crate::ai::BoxFuture;

pub trait Clock: Send + Sync {
    /// The current instant (UTC).
    fn now(&self) -> Timestamp;

    /// A controlled clock can supply the instant for a database-time check.
    /// Production clocks defer to PostgreSQL after the relevant locks are held.
    fn database_time_override(&self) -> Option<Timestamp> {
        None
    }

    /// Completes once `duration` has passed on this clock.
    fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()>;
}

/// Wall-clock time and Tokio timers.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()> {
        Box::pin(tokio::time::sleep(duration))
    }
}

/// A clock that moves only when told to. `sleep` returns at once and moves the clock forward by
/// the requested duration, and every sleep is recorded.
///
/// A clock can also *hold* some sleeps: a held sleep never completes, never moves the clock, and
/// is not recorded. Tests that talk to a real (loopback) server hold the gateway's request
/// timeout, which would otherwise win its race against real I/O at once.
#[derive(Debug)]
pub struct ManualClock {
    now: Mutex<Timestamp>,
    sleeps: Mutex<Vec<Duration>>,
    hold: Hold,
}

/// Which sleeps a [`ManualClock`] never completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    Nothing,
    Exactly(Duration),
    Every,
}

impl ManualClock {
    pub fn new(start: Timestamp) -> Self {
        Self {
            now: Mutex::new(start),
            sleeps: Mutex::new(Vec::new()),
            hold: Hold::Nothing,
        }
    }

    /// Sleeps of exactly `duration` never complete.
    pub fn holding(mut self, duration: Duration) -> Self {
        self.hold = Hold::Exactly(duration);
        self
    }

    /// No sleep ever completes: time stands still and no timeout fires.
    pub fn holding_every_sleep(mut self) -> Self {
        self.hold = Hold::Every;
        self
    }

    pub fn set(&self, now: Timestamp) {
        *self.now.lock().expect("clock lock") = now;
    }

    pub fn advance(&self, by: Duration) {
        let mut now = self.now.lock().expect("clock lock");
        *now = add(*now, by);
    }

    /// Every duration passed to [`Clock::sleep`], in order.
    pub fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().expect("clock lock").clone()
    }
}

impl Clock for ManualClock {
    fn database_time_override(&self) -> Option<Timestamp> {
        Some(self.now())
    }

    fn now(&self) -> Timestamp {
        *self.now.lock().expect("clock lock")
    }

    fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()> {
        let held = match self.hold {
            Hold::Nothing => false,
            Hold::Exactly(held) => held == duration,
            Hold::Every => true,
        };
        if held {
            return Box::pin(std::future::pending());
        }
        // The clock moves when the future is first polled, not when it is created: a timeout
        // that loses its race against an answer never moves the clock.
        Box::pin(async move {
            self.sleeps.lock().expect("clock lock").push(duration);
            self.advance(duration);
        })
    }
}

/// `at + by`, saturating at the largest representable instant.
pub(crate) fn add(at: Timestamp, by: Duration) -> Timestamp {
    SignedDuration::try_from(by)
        .ok()
        .and_then(|by| at.checked_add(by).ok())
        .unwrap_or(Timestamp::MAX)
}

/// The time from `now` until `later`, or zero when `later` is not after `now`.
pub(crate) fn until(now: Timestamp, later: Timestamp) -> Duration {
    let nanos = later.as_nanosecond() - now.as_nanosecond();
    u64::try_from(nanos).map_or(Duration::ZERO, Duration::from_nanos)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn manual_sleep_moves_time_without_waiting() {
        let start = Timestamp::from_second(1_800_000_000).unwrap();
        let clock = ManualClock::new(start);
        let pending = clock.sleep(Duration::from_secs(5));
        assert_eq!(
            clock.now(),
            start,
            "creating a sleep does not move the clock"
        );
        pending.await;
        assert_eq!(clock.now(), add(start, Duration::from_secs(5)));
        assert_eq!(clock.sleeps(), vec![Duration::from_secs(5)]);
        assert_eq!(until(start, clock.now()), Duration::from_secs(5));
        assert_eq!(until(clock.now(), start), Duration::ZERO);
    }

    #[tokio::test]
    async fn held_sleeps_never_complete_and_never_move_the_clock() {
        let start = Timestamp::from_second(1_800_000_000).unwrap();
        let clock = ManualClock::new(start).holding(Duration::from_secs(60));
        let answer = async { "answered" };
        let outcome = tokio::select! {
            biased;
            () = clock.sleep(Duration::from_secs(60)) => "timed out",
            outcome = answer => outcome,
        };
        assert_eq!(outcome, "answered");
        clock.sleep(Duration::from_secs(2)).await;
        assert_eq!(clock.sleeps(), vec![Duration::from_secs(2)]);
        assert_eq!(clock.now(), add(start, Duration::from_secs(2)));

        let frozen = ManualClock::new(start).holding_every_sleep();
        let outcome = tokio::select! {
            biased;
            () = frozen.sleep(Duration::from_millis(1)) => "slept",
            () = std::future::ready(()) => "ready",
        };
        assert_eq!(outcome, "ready");
        assert!(frozen.sleeps().is_empty());
        assert_eq!(frozen.now(), start);
    }
}
