//! The seeded random generator of the load profile: SplitMix64, so a run draws the same
//! operations from the same seed on every machine.

/// SplitMix64 (Steele, Lea, and Flood). Not for security.
#[derive(Debug, Clone)]
pub struct SeededRng {
    state: u64,
}

impl SeededRng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// The generator of one session: the run's seed mixed with the session's index.
    pub fn for_session(seed: u64, session: u64) -> Self {
        let mut mixer = Self::new(seed ^ session.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        // Decorrelate neighbouring sessions.
        Self::new(mixer.next_u64())
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A value in `0..bound`. `bound` must be above zero.
    pub fn below(&mut self, bound: usize) -> usize {
        assert!(bound > 0, "an empty range has no value");
        // The bias of a 64-bit modulo over a small bound is below 2^-40.
        (self.next_u64() % bound as u64) as usize
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn the_same_seed_draws_the_same_sequence() {
        let mut a = SeededRng::new(7);
        let mut b = SeededRng::new(7);
        assert!((0..100).all(|_| a.next_u64() == b.next_u64()));
    }

    #[test]
    fn splitmix64_matches_its_reference_vector() {
        // The first outputs of the reference implementation for seed 1234567.
        let mut rng = SeededRng::new(1_234_567);
        assert_eq!(rng.next_u64(), 6_457_827_717_110_365_317);
        assert_eq!(rng.next_u64(), 3_203_168_211_198_807_973);
    }

    proptest! {
        #[test]
        fn below_stays_in_range(seed in any::<u64>(), bound in 1usize..10_000) {
            let mut rng = SeededRng::new(seed);
            for _ in 0..50 {
                prop_assert!(rng.below(bound) < bound);
            }
        }

        #[test]
        fn sessions_of_one_seed_draw_different_sequences(seed in any::<u64>(), a in 0u64..50, b in 0u64..50) {
            prop_assume!(a != b);
            let mut first = SeededRng::for_session(seed, a);
            let mut second = SeededRng::for_session(seed, b);
            let first: Vec<u64> = (0..4).map(|_| first.next_u64()).collect();
            let second: Vec<u64> = (0..4).map(|_| second.next_u64()).collect();
            prop_assert_ne!(first, second);
        }
    }
}
