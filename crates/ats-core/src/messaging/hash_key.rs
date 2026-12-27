//! The stable screening hash key (ADR 0018 A6).
//!
//! Ownership digests have a distinct domain with no organization input. The installation-wide
//! check prevents two different keys from producing ownership digests in the same database.

use crate::country_packs::CountryPackRegistry;
use base64::Engine as _;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use sqlx::PgPool;
use subtle::ConstantTimeEq;

use super::ChannelKind;
use crate::config::{ConfigError, lookup_var};
use crate::ids::{ChannelAccountId, OrganizationId};
use crate::secret::Secret;

pub const KEY_VARIABLE: &str = "SCREENING_HASH_KEY";

#[derive(Debug, Clone)]
pub struct HashKey(Secret<[u8; 32]>);

#[derive(Debug, thiserror::Error)]
pub enum HashKeyError {
    #[error("SCREENING_HASH_KEY is not configured")]
    Missing,
    #[error("SCREENING_HASH_KEY does not match the database's screening key")]
    Mismatch,
    #[error("the screening key check could not be read")]
    Database(#[from] sqlx::Error),
}

impl HashKey {
    /// An absent key disables account-secret writes. Invalid values are configuration errors.
    pub fn from_lookup(
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, ConfigError> {
        let Some(raw) = lookup_var(lookup, KEY_VARIABLE).map(Secret::new) else {
            return Ok(None);
        };
        let invalid = ConfigError::Invalid { name: KEY_VARIABLE };
        let bytes = Secret::new(
            base64::engine::general_purpose::STANDARD
                .decode(raw.expose().trim())
                .map_err(|_| invalid.clone())?,
        );
        let root = <[u8; 32]>::try_from(bytes.expose().as_slice()).map_err(|_| invalid)?;
        Ok(Some(Self(Secret::new(root))))
    }

    fn digest(&self, domain: &[u8], value: &[u8]) -> [u8; 32] {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(self.0.expose()).expect("HMAC accepts a 256-bit key");
        mac.update(domain);
        mac.update(&(value.len() as u64).to_be_bytes());
        mac.update(value);
        mac.finalize().into_bytes().into()
    }

    /// The first configured process records the check; concurrent starts converge on that row.
    /// Every later process must use the same root key. The check never stores the root itself.
    pub async fn check_database(&self, pool: &PgPool) -> Result<(), HashKeyError> {
        let expected = self.digest(b"talvoro:screening-key-check:v1\0", b"");
        sqlx::query(
            "INSERT INTO screening_key_check (singleton, check_value) VALUES (true, $1)
             ON CONFLICT DO NOTHING",
        )
        .bind(&expected[..])
        .execute(pool)
        .await?;
        let stored: Vec<u8> =
            sqlx::query_scalar("SELECT check_value FROM screening_key_check WHERE singleton")
                .fetch_one(pool)
                .await?;
        if bool::from(stored.ct_eq(&expected[..])) {
            Ok(())
        } else {
            Err(HashKeyError::Mismatch)
        }
    }

    /// The routing and suppression digest of a canonical address (ADR 0018 A6): an E.164 number,
    /// or a normalized email. A phone number is digested in its Country Pack's canonical mobile
    /// form.
    pub fn address_digest(
        &self,
        organization: OrganizationId,
        channel: ChannelKind,
        address: &str,
    ) -> [u8; 32] {
        let mobile = matches!(channel, ChannelKind::Whatsapp | ChannelKind::Sms)
            .then(|| {
                CountryPackRegistry::packs()
                    .iter()
                    .find_map(|pack| pack.canonical_mobile(address))
            })
            .flatten();
        let address = mobile.as_deref().unwrap_or(address);
        self.digest_fields(
            b"talvoro:screening-address:v1\0",
            &[
                organization.as_uuid().as_bytes(),
                channel.as_str().as_bytes(),
                address.as_bytes(),
            ],
        )
    }

    /// The digest of a provider's message ID, byte for byte as the provider gave it (ADR 0018
    /// A6): the deduplication key, and the match of a reply context and a receipt.
    pub fn message_id_digest(
        &self,
        organization: OrganizationId,
        channel: ChannelKind,
        account: ChannelAccountId,
        provider_id: &str,
    ) -> [u8; 32] {
        self.digest_fields(
            b"talvoro:screening-message-id:v1\0",
            &[
                organization.as_uuid().as_bytes(),
                channel.as_str().as_bytes(),
                account.as_uuid().as_bytes(),
                provider_id.as_bytes(),
            ],
        )
    }

    /// [`Self::digest`] over several fields, each with its length, so no two lists of fields
    /// read as one.
    fn digest_fields(&self, domain: &[u8], fields: &[&[u8]]) -> [u8; 32] {
        let mut value = Vec::new();
        for field in fields {
            value.extend_from_slice(&(field.len() as u64).to_be_bytes());
            value.extend_from_slice(field);
        }
        self.digest(domain, &value)
    }

    /// The cross-organization digest covered by the app-secret ownership index (ADR 0018 A1).
    /// There is exactly one variable-width field, with its length encoded explicitly.
    pub fn webhook_secret_digest(&self, secret: &Secret<String>) -> [u8; 32] {
        self.digest(
            b"talvoro:messaging-webhook-secret:v1\0",
            secret.expose().as_bytes(),
        )
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    // Pinned vectors of the v1 encodings, computed independently: HMAC-SHA256 over the domain,
    // the length of the value, and each field behind its 8-byte big-endian length.
    #[test]
    fn address_and_message_digests_match_the_pinned_vectors() {
        let key = HashKey(Secret::new(std::array::from_fn(|index| index as u8)));
        let org = OrganizationId::from_uuid(
            Uuid::parse_str("33333333-3333-4333-8333-333333333333").unwrap(),
        );
        let account = ChannelAccountId::from_uuid(
            Uuid::parse_str("44444444-4444-4444-8444-444444444444").unwrap(),
        );
        assert_eq!(
            hex::encode(key.address_digest(org, ChannelKind::Whatsapp, "+5511999990000")),
            "a42b314309d44f65f42af0b6a2187181dc004d3b51fdca9dae5b7c2371d3e5aa"
        );
        assert_eq!(
            hex::encode(key.message_id_digest(org, ChannelKind::Whatsapp, account, "wamid.AbC")),
            "0cc98058a4e3e2b18cfcad12c36eba58fbe1a8e3d3750ccff2986f2bf2a51e7e"
        );
    }
}
