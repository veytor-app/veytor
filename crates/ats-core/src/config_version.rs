//! The version of a configuration that is saved as a whole, so that a save can say which state
//! it replaces. Computed on read from the stored values, never stored.

use sha2::{Digest, Sha256};

/// A SHA-256 over length-prefixed values, separated by domain.
pub(crate) struct Version(Sha256);

impl Version {
    pub(crate) fn new(domain: &str) -> Self {
        Self(Sha256::new()).value(domain.as_bytes())
    }

    pub(crate) fn value(mut self, value: impl AsRef<[u8]>) -> Self {
        let value = value.as_ref();
        self.0.update((value.len() as u64).to_be_bytes());
        self.0.update(value);
        self
    }

    /// An absent value differs from an empty one.
    pub(crate) fn optional(self, value: Option<&str>) -> Self {
        match value {
            Some(value) => self.value([1]).value(value),
            None => self.value([0]),
        }
    }

    pub(crate) fn finish(self) -> String {
        hex::encode(self.0.finalize())
    }
}

/// Whether `value` has the form of a version: 64 lower-case hex characters.
pub fn is_well_formed(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether a save that expects `expected` replaces a state its caller has not seen. `expected`
/// is `None` when the caller says nothing, and `Some(None)` when it saw no configuration.
pub fn is_stale(expected: Option<Option<&str>>, current: Option<&str>) -> bool {
    expected.is_some_and(|expected| expected != current)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn version(values: &[Option<String>]) -> String {
        values
            .iter()
            .fold(Version::new("test"), |version, value| {
                version.optional(value.as_deref())
            })
            .finish()
    }

    proptest! {
        #[test]
        fn different_values_have_different_well_formed_versions(
            left in prop::collection::vec(prop::option::of("[a-b]{0,3}"), 0..4),
            right in prop::collection::vec(prop::option::of("[a-b]{0,3}"), 0..4),
        ) {
            prop_assert!(is_well_formed(&version(&left)));
            prop_assert_eq!(version(&left) == version(&right), left == right);
        }
    }

    #[test]
    fn only_64_lower_case_hex_characters_are_well_formed() {
        assert!(is_well_formed(&"0a".repeat(32)));
        for bad in [
            String::new(),
            "a".repeat(63),
            "a".repeat(65),
            "A".repeat(64),
            "g".repeat(64),
            "é".repeat(32),
        ] {
            assert!(!is_well_formed(&bad), "{bad:?}");
        }
    }

    #[test]
    fn only_a_caller_that_names_another_state_is_stale() {
        assert!(!is_stale(None, Some("a")));
        assert!(!is_stale(Some(None), None));
        assert!(!is_stale(Some(Some("a")), Some("a")));
        assert!(is_stale(Some(None), Some("a")));
        assert!(is_stale(Some(Some("a")), None));
        assert!(is_stale(Some(Some("a")), Some("b")));
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_version_of_values_is_fixed() {
        assert_eq!(
            Version::new("test")
                .value("a")
                .optional(None)
                .optional(Some("b"))
                .finish(),
            "f1e13c5a96b05158648b17f3d43ec38582d287df1cc2d190f3586d6004ddcddd"
        );
    }
}
