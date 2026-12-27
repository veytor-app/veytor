//! Tokens sent in email links: invitations and password resets (spec §4, §7.4, §7.5;
//! ADR 0003 §3).
//!
//! A token is 32 bytes from the operating system's random source, base64url-encoded (no padding)
//! in the link's URL fragment (`/auth/reset-password#token=…`), so it never reaches a server
//! log. The browser sends it back in a request body. The database stores only its SHA-256 and
//! finds it by indexed equality, as it does for session tokens.

use std::fmt;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

/// The length of a link token, in bytes.
pub const TOKEN_BYTES: usize = 32;

/// A link token. `Debug` never shows it, and it has no `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct LinkToken {
    bytes: [u8; TOKEN_BYTES],
    encoded: String,
}

impl LinkToken {
    /// A new token from the operating system's random source.
    pub fn generate() -> Self {
        let mut bytes = [0u8; TOKEN_BYTES];
        OsRng.fill_bytes(&mut bytes);
        Self {
            bytes,
            encoded: URL_SAFE_NO_PAD.encode(bytes),
        }
    }

    /// The token that holds `bytes`, for a value derived from a key (a recovery handle).
    pub(crate) fn from_bytes(bytes: [u8; TOKEN_BYTES]) -> Self {
        Self {
            bytes,
            encoded: URL_SAFE_NO_PAD.encode(bytes),
        }
    }

    /// Parses a token from a request body. Anything but 32 base64url bytes is `None`: such a
    /// token names nothing.
    pub fn parse(value: &str) -> Option<Self> {
        let decoded = URL_SAFE_NO_PAD.decode(value).ok()?;
        let bytes: [u8; TOKEN_BYTES] = decoded.try_into().ok()?;
        Some(Self {
            bytes,
            encoded: value.to_owned(),
        })
    }

    /// The encoded token, for the email link only.
    pub fn expose(&self) -> &str {
        &self.encoded
    }

    /// The SHA-256 the server stores.
    pub fn hash(&self) -> [u8; 32] {
        Sha256::digest(self.bytes).into()
    }

    /// The link `{origin}{path}#token={token}`. The token is in the fragment, which browsers
    /// never send to a server.
    pub fn link(&self, origin: &str, path: &str) -> String {
        format!(
            "{}{path}#token={}",
            origin.trim_end_matches('/'),
            self.encoded
        )
    }
}

impl fmt::Debug for LinkToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LinkToken([REDACTED])")
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn tokens_are_32_random_bytes_and_hide_in_debug() {
        let token = LinkToken::generate();
        assert_eq!(token.expose().len(), 43);
        assert_ne!(LinkToken::generate().hash(), token.hash());
        assert_eq!(format!("{token:?}"), "LinkToken([REDACTED])");
        for bad in ["", "abc", "!!!!", &"A".repeat(44), &"A".repeat(42)] {
            assert!(LinkToken::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_link_carries_the_token_in_the_fragment_only() {
        let token = LinkToken::generate();
        let link = token.link("https://ats.example.com/", "/auth/reset-password");
        let (before, fragment) = link.split_once('#').unwrap();
        assert_eq!(before, "https://ats.example.com/auth/reset-password");
        assert!(!before.contains(token.expose()));
        assert_eq!(fragment, format!("token={}", token.expose()));
    }

    proptest! {
        /// Parsing the encoded form gives back a token with the same hash; the hash never
        /// contains the token's bytes.
        #[test]
        fn parsing_round_trips(bytes in proptest::array::uniform32(any::<u8>())) {
            let encoded = URL_SAFE_NO_PAD.encode(bytes);
            let token = LinkToken::parse(&encoded).unwrap();
            prop_assert_eq!(token.expose(), encoded.as_str());
            let expected: [u8; 32] = Sha256::digest(bytes).into();
            prop_assert_eq!(token.hash(), expected);
        }
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_stored_hash_is_fixed() {
        assert_eq!(
            hex::encode(LinkToken::from_bytes([3; TOKEN_BYTES]).hash()),
            "648aa5c579fb30f38af744d97d6ec840c7a91277a499a0d780f3e7314eca090b"
        );
    }
}
