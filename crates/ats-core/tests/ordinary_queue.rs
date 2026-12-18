//! The ordinary queue contract shared by producers and workers.

use std::time::Duration;

use ats_core::queue::StageEntryPolicy;
use proptest::prelude::*;

#[test]
fn stage_entry_has_six_task_attempts_with_exponential_retry() {
    let policy = StageEntryPolicy::new(Duration::from_secs(30)).unwrap();
    assert_eq!(policy.max_attempts(), 6);
    assert_eq!(policy.retry_delay(1), Duration::from_secs(30));
    assert_eq!(policy.retry_delay(2), Duration::from_secs(60));
    assert_eq!(policy.retry_delay(5), Duration::from_secs(480));
    assert_eq!(policy.retry_delay(6), Duration::from_secs(900));
    assert_eq!(policy.retry_delay(u32::MAX), Duration::from_secs(900));
}

#[test]
fn invalid_send_deadlines_are_refused() {
    assert!(StageEntryPolicy::new(Duration::ZERO).is_err());
    assert!(StageEntryPolicy::new(Duration::MAX).is_err());
}

proptest! {
    #[test]
    fn stage_entry_budget_covers_one_hundred_serial_recipients(deadline_seconds in 1_u64..3600) {
        let deadline = Duration::from_secs(deadline_seconds);
        let policy = StageEntryPolicy::new(deadline).unwrap();
        // A run can do two bounded 15-second database transactions in addition to its send.
        prop_assert!(policy.execution_budget() >= 100 * (deadline + Duration::from_secs(30)));
    }
}
