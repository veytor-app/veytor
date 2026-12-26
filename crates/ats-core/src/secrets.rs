//! Encryption of stored third-party secrets (ADR 0003 §6): AES-256-GCM from `ring::aead` under
//! the keys of `SECRETS_ENCRYPTION_KEYS`.
//!
//! - `SECRETS_ENCRYPTION_KEYS` is a comma-separated list of `<key_version>:<base64 32-byte key>`
//!   entries. The first entry encrypts; every entry decrypts. It is never logged.
//! - The stored form is one `bytea`: a format byte, the key version (4 bytes, big-endian), a
//!   fresh random 96-bit nonce, and the ciphertext with its tag.
//! - The associated data binds the ciphertext to its organization, table, and column, so a
//!   ciphertext copied to another organization's row, or to another column, fails to decrypt.

use std::collections::BTreeSet;
use std::fmt;

use base64::Engine as _;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::config::{ConfigError, env_lookup, lookup_var};
use crate::ids::OrganizationId;
use crate::secret::Secret;

/// The variable that holds the keys.
pub const KEYS_VARIABLE: &str = "SECRETS_ENCRYPTION_KEYS";

/// The first byte of every stored secret: the layout described in the module documentation.
const FORMAT_V1: u8 = 1;
const HEADER_LEN: usize = 1 + 4 + NONCE_LEN;
const TAG_LEN: usize = 16;

/// Where a stored secret lives. It is the associated data of its encryption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecretContext {
    pub organization_id: OrganizationId,
    pub table: &'static str,
    pub column: &'static str,
    /// The row, when a ciphertext must not decrypt in another row of the same column. `None`
    /// for one secret per organization.
    pub row_id: Option<Uuid>,
}

impl SecretContext {
    fn associated_data(&self) -> Vec<u8> {
        let mut data = format!(
            "talvoro-secret:v1:{}:{}:{}",
            self.organization_id, self.table, self.column
        );
        if let Some(row) = self.row_id {
            data.push(':');
            data.push_str(&row.to_string());
        }
        data.into_bytes()
    }
}

/// A secret that cannot be decrypted. Carries no part of the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DecryptError {
    /// The stored bytes are not in a known layout.
    #[error("the stored secret is malformed")]
    Malformed,
    /// The stored secret names a key version that is not configured.
    #[error("the stored secret names key version {0}, which is not configured")]
    UnknownKey(u32),
    /// The tag does not verify: a wrong key, another organization's or column's ciphertext, or
    /// changed bytes.
    #[error("the stored secret does not decrypt in this context")]
    Rejected,
}

/// Encryption failed: the operating system's random source is unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the secret could not be encrypted")]
pub struct EncryptError;

struct Key {
    version: u32,
    key: LessSafeKey,
}

/// The configured encryption keys. `Debug` lists the key versions only.
pub struct SecretKeys {
    /// Never empty. The first key encrypts.
    keys: Vec<Key>,
    random: SystemRandom,
}

impl fmt::Debug for SecretKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretKeys")
            .field("versions", &self.versions())
            .finish_non_exhaustive()
    }
}

impl SecretKeys {
    /// Reads `SECRETS_ENCRYPTION_KEYS` from the environment. `Ok(None)` when it is unset.
    pub fn from_env() -> Result<Option<Self>, ConfigError> {
        Self::from_lookup(env_lookup)
    }

    /// Reads `SECRETS_ENCRYPTION_KEYS` from any source. `Ok(None)` when it is unset or empty.
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, ConfigError> {
        lookup_var(&lookup, KEYS_VARIABLE)
            .map(|raw| Self::parse(&Secret::new(raw)))
            .transpose()
    }

    /// Parses `<key_version>:<base64 32-byte key>, …`. A malformed entry, a key that is not 32
    /// bytes, or a repeated version is [`ConfigError::Invalid`]; the error never contains a
    /// value.
    pub fn parse(raw: &Secret<String>) -> Result<Self, ConfigError> {
        let invalid = ConfigError::Invalid {
            name: KEYS_VARIABLE,
        };
        let mut keys = Vec::new();
        let mut versions = BTreeSet::new();
        for entry in raw.expose().split(',').map(str::trim) {
            if entry.is_empty() {
                continue;
            }
            let (version, encoded) = entry.split_once(':').ok_or(invalid.clone())?;
            let version: u32 = version.trim().parse().map_err(|_| invalid.clone())?;
            let bytes = Secret::new(
                base64::engine::general_purpose::STANDARD
                    .decode(encoded.trim())
                    .map_err(|_| invalid.clone())?,
            );
            if bytes.expose().len() != 32 || !versions.insert(version) {
                return Err(invalid);
            }
            let key = UnboundKey::new(&AES_256_GCM, bytes.expose()).map_err(|_| invalid.clone())?;
            keys.push(Key {
                version,
                key: LessSafeKey::new(key),
            });
        }
        if keys.is_empty() {
            return Err(invalid);
        }
        Ok(Self {
            keys,
            random: SystemRandom::new(),
        })
    }

    /// The configured key versions.
    pub fn versions(&self) -> BTreeSet<u32> {
        self.keys.iter().map(|key| key.version).collect()
    }

    /// The version of the key that encrypts.
    pub fn current_version(&self) -> u32 {
        self.keys[0].version
    }

    /// Encrypts `plaintext` for `context` under the first key, with a fresh random nonce.
    pub fn encrypt(
        &self,
        plaintext: &[u8],
        context: &SecretContext,
    ) -> Result<Vec<u8>, EncryptError> {
        let key = &self.keys[0];
        let mut nonce = [0u8; NONCE_LEN];
        self.random.fill(&mut nonce).map_err(|_| EncryptError)?;
        let mut sealed = plaintext.to_vec();
        key.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(context.associated_data()),
                &mut sealed,
            )
            .map_err(|_| EncryptError)?;
        let mut stored = Vec::with_capacity(HEADER_LEN + sealed.len());
        stored.push(FORMAT_V1);
        stored.extend_from_slice(&key.version.to_be_bytes());
        stored.extend_from_slice(&nonce);
        stored.extend_from_slice(&sealed);
        Ok(stored)
    }

    /// Decrypts a value [`Self::encrypt`] stored for exactly this `context`.
    ///
    /// The plaintext is decrypted in place in a buffer that is wiped when it is dropped, and is
    /// not copied here. What a caller derives from it is not all covered: a text value handed to
    /// a client lives in a [`Secret`] that is not wiped, and so do the copies the HTTP and OIDC
    /// clients make, the HMAC key state of a signature, and the response body that shows a new
    /// endpoint secret once.
    pub fn decrypt(
        &self,
        stored: &[u8],
        context: &SecretContext,
    ) -> Result<Secret<Zeroizing<Vec<u8>>>, DecryptError> {
        let version = key_version(stored)?;
        let key = self
            .keys
            .iter()
            .find(|key| key.version == version)
            .ok_or(DecryptError::UnknownKey(version))?;
        let nonce: [u8; NONCE_LEN] = stored[5..HEADER_LEN]
            .try_into()
            .map_err(|_| DecryptError::Malformed)?;
        let mut sealed = Zeroizing::new(stored[HEADER_LEN..].to_vec());
        let length = key
            .key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(context.associated_data()),
                &mut sealed,
            )
            .map_err(|_| DecryptError::Rejected)?
            .len();
        sealed.truncate(length);
        Ok(Secret::new(sealed))
    }
}

/// The key version a stored secret names, read without decrypting it.
pub fn key_version(stored: &[u8]) -> Result<u32, DecryptError> {
    if stored.len() < HEADER_LEN + TAG_LEN || stored[0] != FORMAT_V1 {
        return Err(DecryptError::Malformed);
    }
    let version: [u8; 4] = stored[1..5]
        .try_into()
        .map_err(|_| DecryptError::Malformed)?;
    Ok(u32::from_be_bytes(version))
}

/// Test keys: `<version>:<base64 of 32 bytes of `fill`>`. Never use outside tests.
#[cfg(any(test, feature = "test-support"))]
pub fn test_key_entry(version: u32, fill: u8) -> String {
    format!(
        "{version}:{}",
        base64::engine::general_purpose::STANDARD.encode([fill; 32])
    )
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn keys(raw: &str) -> SecretKeys {
        SecretKeys::parse(&Secret::new(raw.to_owned())).unwrap()
    }

    fn context(organization_id: OrganizationId) -> SecretContext {
        SecretContext {
            organization_id,
            table: "llm_credentials",
            column: "api_key_ciphertext",
            row_id: None,
        }
    }

    #[test]
    fn parses_versions_and_encrypts_with_the_first_key() {
        let keyring = keys(&format!(
            "{}, {}",
            test_key_entry(7, 1),
            test_key_entry(3, 2)
        ));
        assert_eq!(keyring.versions(), BTreeSet::from([3, 7]));
        assert_eq!(keyring.current_version(), 7);
        let ctx = context(OrganizationId::new());
        let stored = keyring.encrypt(b"sk-planted", &ctx).unwrap();
        assert_eq!(key_version(&stored), Ok(7));
        assert_eq!(
            keyring.decrypt(&stored, &ctx).unwrap().expose().as_slice(),
            b"sk-planted"
        );
        assert!(!format!("{keyring:?}").contains(&test_key_entry(7, 1)[2..]));
    }

    #[test]
    fn a_decrypted_secret_is_wiped_when_it_is_dropped() {
        fn wiped_on_drop<T: zeroize::ZeroizeOnDrop>(_: &T) {}
        let keyring = keys(&test_key_entry(1, 1));
        let ctx = context(OrganizationId::new());
        let stored = keyring.encrypt(b"sk-planted", &ctx).unwrap();
        wiped_on_drop(keyring.decrypt(&stored, &ctx).unwrap().expose());
    }

    #[test]
    fn rejects_bad_key_lists_without_printing_them() {
        for raw in [
            "",
            " , ",
            "nonsense",
            "1:not-base64!!",
            "x:AAAA",
            &format!(
                "1:{}",
                base64::engine::general_purpose::STANDARD.encode([9u8; 16])
            ),
            &format!("{},{}", test_key_entry(1, 1), test_key_entry(1, 2)),
        ] {
            let err = SecretKeys::parse(&Secret::new(raw.to_owned())).unwrap_err();
            assert_eq!(
                err,
                ConfigError::Invalid {
                    name: KEYS_VARIABLE
                },
                "{raw}"
            );
        }
        assert!(SecretKeys::from_lookup(|_| None).unwrap().is_none());
        assert!(
            SecretKeys::from_lookup(|_| Some("  ".to_owned()))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_rotated_list_still_decrypts_old_secrets() {
        let ctx = context(OrganizationId::new());
        let old = keys(&test_key_entry(1, 1));
        let stored = old.encrypt(b"value", &ctx).unwrap();
        let rotated = keys(&format!(
            "{},{}",
            test_key_entry(2, 2),
            test_key_entry(1, 1)
        ));
        assert_eq!(
            rotated.decrypt(&stored, &ctx).unwrap().expose().as_slice(),
            b"value"
        );
        assert_eq!(
            key_version(&rotated.encrypt(b"value", &ctx).unwrap()),
            Ok(2)
        );
        let without_old = keys(&test_key_entry(2, 2));
        assert_eq!(
            without_old.decrypt(&stored, &ctx).unwrap_err(),
            DecryptError::UnknownKey(1)
        );
    }

    #[test]
    fn malformed_stored_values_are_rejected() {
        let keyring = keys(&test_key_entry(1, 1));
        let ctx = context(OrganizationId::new());
        assert_eq!(
            keyring.decrypt(&[], &ctx).unwrap_err(),
            DecryptError::Malformed
        );
        let mut stored = keyring.encrypt(b"value", &ctx).unwrap();
        stored[0] = 2;
        assert_eq!(
            keyring.decrypt(&stored, &ctx).unwrap_err(),
            DecryptError::Malformed
        );
    }

    proptest! {
        /// Round trip in its own context; another organization, table, or column, a changed
        /// byte, or another key never decrypts.
        #[test]
        fn a_secret_decrypts_only_in_its_own_context(
            plaintext in proptest::collection::vec(any::<u8>(), 0..256),
            flip in any::<prop::sample::Index>(),
        ) {
            let keyring = keys(&test_key_entry(1, 1));
            let ctx = context(OrganizationId::new());
            let stored = keyring.encrypt(&plaintext, &ctx).unwrap();
            let opened = keyring.decrypt(&stored, &ctx).unwrap();
            prop_assert_eq!(opened.expose().as_slice(), plaintext.as_slice());
            prop_assert!(plaintext.len() < 8 || !stored.windows(plaintext.len()).any(|w| w == plaintext.as_slice()));

            let other_org = context(OrganizationId::new());
            prop_assert_eq!(keyring.decrypt(&stored, &other_org).unwrap_err(), DecryptError::Rejected);
            let other_column = SecretContext { column: "other_column", ..ctx };
            prop_assert_eq!(keyring.decrypt(&stored, &other_column).unwrap_err(), DecryptError::Rejected);
            let other_table = SecretContext { table: "other_table", ..ctx };
            prop_assert_eq!(keyring.decrypt(&stored, &other_table).unwrap_err(), DecryptError::Rejected);

            let mut tampered = stored.clone();
            let i = 5 + flip.index(tampered.len() - 5);
            tampered[i] ^= 0x01;
            prop_assert_eq!(keyring.decrypt(&tampered, &ctx).unwrap_err(), DecryptError::Rejected);

            let other_key = keys(&test_key_entry(1, 2));
            prop_assert_eq!(other_key.decrypt(&stored, &ctx).unwrap_err(), DecryptError::Rejected);
        }

        /// Two encryptions of the same value never repeat (fresh nonce).
        #[test]
        fn every_encryption_uses_a_fresh_nonce(plaintext in proptest::collection::vec(any::<u8>(), 0..64)) {
            let keyring = keys(&test_key_entry(1, 1));
            let ctx = context(OrganizationId::new());
            prop_assert_ne!(keyring.encrypt(&plaintext, &ctx).unwrap(), keyring.encrypt(&plaintext, &ctx).unwrap());
        }
    }
}
