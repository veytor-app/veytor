//! [`ObjectKey`]: the only way to name an object.

use std::fmt;

use uuid::Uuid;

/// The longest key, in bytes.
pub const MAX_KEY_BYTES: usize = 512;

/// A validated object key.
///
/// Grammar: 1 to 512 bytes of `a-z A-Z 0-9 / - _ .`, made of `/`-separated segments, where no
/// segment is empty, `.`, or `..` (so there is no leading or trailing `/` and no `//`).
///
/// Keys are built only through [`ObjectKey::for_organization`], which produces
/// `orgs/<organization_id>/<namespace>/<id>`: every object belongs to exactly one organization
/// by construction. A raw user-supplied file name never becomes a key.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectKey(String);

/// Why a key was rejected. Fixed text: it never echoes the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("the object key is empty or longer than 512 bytes")]
    Length,
    #[error("the object key contains a character outside a-z A-Z 0-9 / - _ .")]
    Character,
    #[error("the object key has an empty, \".\", or \"..\" segment")]
    Segment,
    #[error("the object key namespace must be a single segment")]
    Namespace,
}

impl ObjectKey {
    /// `orgs/<organization_id>/<namespace>/<id>`. `namespace` is one segment (for example
    /// `resumes`); `id` is one or more segments the caller generated (for example a UUID),
    /// never a user-supplied file name.
    pub fn for_organization(
        organization_id: Uuid,
        namespace: &str,
        id: &str,
    ) -> Result<Self, KeyError> {
        if namespace.contains('/') {
            return Err(KeyError::Namespace);
        }
        Self::parse(&format!(
            "orgs/{}/{namespace}/{id}",
            organization_id.hyphenated()
        ))
    }

    /// Validates a complete key. Crate-private: outside callers go through
    /// [`ObjectKey::for_organization`]. Used to read keys back from download tokens.
    pub(crate) fn parse(raw: &str) -> Result<Self, KeyError> {
        if raw.is_empty() || raw.len() > MAX_KEY_BYTES {
            return Err(KeyError::Length);
        }
        if !raw.bytes().all(is_key_byte) {
            return Err(KeyError::Character);
        }
        if raw
            .split('/')
            .any(|segment| matches!(segment, "" | "." | ".."))
        {
            return Err(KeyError::Segment);
        }
        Ok(Self(raw.to_owned()))
    }

    /// A key read back from a column that holds keys this application built.
    pub fn parse_stored(raw: &str) -> Result<Self, KeyError> {
        Self::parse(raw)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this key belongs to `organization_id`.
    pub fn belongs_to(&self, organization_id: Uuid) -> bool {
        self.0
            .strip_prefix("orgs/")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(org, _)| org == organization_id.hyphenated().to_string())
    }
}

fn is_key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.')
}

impl fmt::Debug for ObjectKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjectKey({})", self.0)
    }
}

impl fmt::Display for ObjectKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ObjectKey {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The documented grammar, written independently of [`ObjectKey::parse`].
    fn matches_grammar(key: &str) -> bool {
        (1..=MAX_KEY_BYTES).contains(&key.len())
            && !key.starts_with('/')
            && !key.ends_with('/')
            && !key.contains("//")
            && key.split('/').all(|segment| {
                segment != "."
                    && segment != ".."
                    && !segment.is_empty()
                    && segment
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            })
    }

    #[test]
    fn rejects_each_documented_case() {
        for (raw, error) in [
            ("", KeyError::Length),
            ("a/../b", KeyError::Segment),
            ("..", KeyError::Segment),
            ("a/./b", KeyError::Segment),
            (".", KeyError::Segment),
            ("a//b", KeyError::Segment),
            ("/a", KeyError::Segment),
            ("a/", KeyError::Segment),
            ("a b", KeyError::Character),
            ("a\\b", KeyError::Character),
            ("caf\u{e9}", KeyError::Character),
            ("a\0b", KeyError::Character),
            ("a%2e", KeyError::Character),
        ] {
            assert_eq!(ObjectKey::parse(raw), Err(error), "{raw:?}");
        }
        assert_eq!(
            ObjectKey::parse(&"a".repeat(513)),
            Err(KeyError::Length),
            "513 bytes"
        );
        assert!(ObjectKey::parse(&"a".repeat(512)).is_ok(), "512 bytes");
        assert!(ObjectKey::parse("a/.hidden/b..c/-_.x").is_ok());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]

        #[test]
        fn every_accepted_key_matches_the_grammar(raw in any::<String>()) {
            if let Ok(key) = ObjectKey::parse(&raw) {
                prop_assert!(matches_grammar(key.as_str()), "{raw:?}");
                prop_assert_eq!(key.as_str(), raw.as_str());
            }
        }

        #[test]
        fn keys_close_to_the_grammar_are_classified_exactly(
            raw in "[a-zA-Z0-9/._ %-]{0,40}",
        ) {
            prop_assert_eq!(ObjectKey::parse(&raw).is_ok(), matches_grammar(&raw), "{:?}", raw);
        }
    }
}
