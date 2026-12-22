use ats_core::pipeline::position::key_between;
use proptest::prelude::*;

fn valid(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_alphanumeric()) && !key.ends_with('0')
}

#[test]
fn chooses_the_shortest_key_nearest_the_midpoint() {
    for (before, after, expected) in [
        (None, None, "V"),
        (None, Some("C"), "6"),
        (Some("C"), Some("O"), "I"),
        (Some("A"), Some("B"), "AV"),
        (Some("A"), Some("A01"), "A00V"),
        (Some("z"), None, "zV"),
        (Some("0z"), Some("1"), "0zV"),
        (Some("AY"), Some("BC"), "B"),
    ] {
        assert_eq!(key_between(before, after).unwrap(), expected);
    }
    assert!(key_between(Some("B"), Some("A")).is_err());
    assert!(key_between(Some("B"), Some("B")).is_err());
}

proptest! {
    #[test]
    fn finds_a_valid_deterministic_key_between_arbitrary_bounds(
        a in "[0-9A-Za-z]{0,32}[1-9A-Za-z]",
        b in "[0-9A-Za-z]{0,32}[1-9A-Za-z]",
    ) {
        let (before, after) = if a <= b { (a.as_str(), b.as_str()) } else { (b.as_str(), a.as_str()) };
        prop_assert!(before < after || key_between(Some(before), Some(after)).is_err());
        for (lower, upper) in [(None, Some(after)), (Some(before), None), (Some(before), Some(after))] {
            if lower == upper {
                continue;
            }
            let key = key_between(lower, upper).unwrap();
            prop_assert!(valid(&key));
            prop_assert!(lower.is_none_or(|lower| lower < key.as_str()));
            prop_assert!(upper.is_none_or(|upper| key.as_str() < upper));
            prop_assert_eq!(&key, &key_between(lower, upper).unwrap());
        }
    }
}
