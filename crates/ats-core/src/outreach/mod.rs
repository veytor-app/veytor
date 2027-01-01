//! Outbound sourcing sequences (`docs/specs/outbound-sourcing-sequences.md`).

pub mod calendar;

/// The organization's limit on first claims per sender in a rolling 24-hour window.
pub fn valid_daily_cap(value: i16) -> bool {
    (1..=200).contains(&value)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn outreach_daily_cap_accepts_exactly_the_inclusive_range(value in any::<i16>()) {
            prop_assert_eq!(super::valid_daily_cap(value), (1..=200).contains(&value));
        }
    }
}
