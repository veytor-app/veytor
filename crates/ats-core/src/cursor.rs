//! Sealed, opaque page cursors (ADR 0012 section 3): an AEAD ciphertext with a random nonce, in
//! base64url, bound to what the caller passes as associated data. A value that does not open
//! says nothing about why.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom as _, SystemRandom};

/// The length of a sealing key.
pub const KEY_BYTES: usize = 32;

/// The system's random source or the cipher failed. Holds nothing of the plaintext.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a cursor could not be sealed")]
pub struct SealFailed;

/// Seals with the current key; opens with it and, during a rotation, with the previous one.
#[derive(Clone)]
pub struct Sealer {
    current: LessSafeKey,
    previous: Option<LessSafeKey>,
}

impl std::fmt::Debug for Sealer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Sealer([REDACTED])")
    }
}

fn key(bytes: &[u8; KEY_BYTES]) -> LessSafeKey {
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, bytes)
        .expect("the key has the length of the algorithm");
    LessSafeKey::new(unbound)
}

impl Sealer {
    pub fn new(current: &[u8; KEY_BYTES], previous: Option<&[u8; KEY_BYTES]>) -> Self {
        Self {
            current: key(current),
            previous: previous.map(key),
        }
    }

    pub fn seal(&self, plaintext: &[u8], associated: &[u8]) -> Result<String, SealFailed> {
        let mut nonce = [0; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| SealFailed)?;
        let mut sealed = plaintext.to_vec();
        self.current
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(associated),
                &mut sealed,
            )
            .map_err(|_| SealFailed)?;
        let mut out = nonce.to_vec();
        out.append(&mut sealed);
        Ok(URL_SAFE_NO_PAD.encode(out))
    }

    /// The plaintext of `value`, or `None` for any value this sealer did not seal for
    /// `associated`.
    pub fn open(&self, value: &str, associated: &[u8]) -> Option<Vec<u8>> {
        let bytes = URL_SAFE_NO_PAD.decode(value).ok()?;
        let (nonce, sealed) = bytes.split_at_checked(NONCE_LEN)?;
        std::iter::once(&self.current)
            .chain(&self.previous)
            .find_map(|key| {
                let mut sealed = sealed.to_vec();
                let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
                let plaintext = key
                    .open_in_place(nonce, Aad::from(associated), &mut sealed)
                    .ok()?;
                Some(plaintext.to_vec())
            })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const OLD: [u8; KEY_BYTES] = [1; KEY_BYTES];
    const NEW: [u8; KEY_BYTES] = [2; KEY_BYTES];

    #[test]
    fn a_cursor_of_another_key_binding_or_content_does_not_open() {
        let sealer = Sealer::new(&OLD, None);
        let sealed = sealer.seal(b"sort key", b"unit a").unwrap();
        assert_eq!(sealer.open(&sealed, b"unit a").unwrap(), b"sort key");
        assert_eq!(sealer.open(&sealed, b"unit b"), None);
        assert_eq!(Sealer::new(&NEW, None).open(&sealed, b"unit a"), None);
        let mut altered = sealed.into_bytes();
        let last = altered.len() / 2;
        altered[last] = if altered[last] == b'A' { b'B' } else { b'A' };
        let altered = String::from_utf8(altered).unwrap();
        assert_eq!(sealer.open(&altered, b"unit a"), None);
        for malformed in ["", "AAAA", "not base64!"] {
            assert_eq!(sealer.open(malformed, b"unit a"), None, "{malformed}");
        }
    }

    #[test]
    fn the_previous_key_opens_and_never_seals() {
        let old = Sealer::new(&OLD, None);
        let rotating = Sealer::new(&NEW, Some(&OLD));
        let sealed = old.seal(b"k", b"a").unwrap();
        assert_eq!(rotating.open(&sealed, b"a").unwrap(), b"k");
        let fresh = rotating.seal(b"k", b"a").unwrap();
        assert_eq!(old.open(&fresh, b"a"), None);
    }

    #[test]
    fn two_sealings_of_one_value_differ_and_show_nothing_of_it() {
        let sealer = Sealer::new(&OLD, None);
        let first = sealer.seal(b"canary-canary-canary", b"a").unwrap();
        assert_ne!(first, sealer.seal(b"canary-canary-canary", b"a").unwrap());
        let bytes = URL_SAFE_NO_PAD.decode(first).unwrap();
        assert!(!bytes.windows(6).any(|window| window == b"canary"));
    }

    proptest! {
        #[test]
        fn what_is_sealed_opens_again(plaintext: Vec<u8>, associated: Vec<u8>) {
            let sealer = Sealer::new(&OLD, None);
            let sealed = sealer.seal(&plaintext, &associated).unwrap();
            prop_assert_eq!(sealer.open(&sealed, &associated), Some(plaintext));
        }
    }
}
