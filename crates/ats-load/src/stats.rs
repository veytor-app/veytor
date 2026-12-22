//! Percentiles over the latencies of a run, computed in process.

/// The nearest-rank percentile of `sorted` (ascending), in the unit of its values. `None` for an
/// empty sample. `percent` is in `1..=100`.
pub fn percentile(sorted: &[u64], percent: u32) -> Option<u64> {
    assert!((1..=100).contains(&percent), "a percentile is 1 to 100");
    if sorted.is_empty() {
        return None;
    }
    let rank = (sorted.len() * percent as usize).div_ceil(100).max(1);
    Some(sorted[rank - 1])
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn nearest_rank_on_a_known_sample() {
        let sample: Vec<u64> = (1..=100).collect();
        assert_eq!(percentile(&sample, 50), Some(50));
        assert_eq!(percentile(&sample, 95), Some(95));
        assert_eq!(percentile(&sample, 99), Some(99));
        assert_eq!(percentile(&sample, 100), Some(100));
        assert_eq!(percentile(&[42], 95), Some(42));
        assert_eq!(percentile(&[], 95), None);
    }

    proptest! {
        #[test]
        fn a_percentile_is_a_member_and_never_decreases(mut sample in proptest::collection::vec(any::<u64>(), 1..300)) {
            sample.sort_unstable();
            let p50 = percentile(&sample, 50).unwrap();
            let p95 = percentile(&sample, 95).unwrap();
            let p99 = percentile(&sample, 99).unwrap();
            prop_assert!(sample.contains(&p50) && sample.contains(&p95) && sample.contains(&p99));
            prop_assert!(p50 <= p95 && p95 <= p99);
            prop_assert!(p99 <= *sample.last().unwrap());
        }
    }
}
