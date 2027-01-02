//! `IDENTITY_DIGEST_KEY` and the keyed digests of ADR 0010 section 2.

use std::fmt;

use base64::Engine as _;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use sqlx::PgPool;
use subtle::ConstantTimeEq;

use super::ProofKind;
use crate::config::{ConfigError, env_lookup, lookup_var};
use crate::ids::OrganizationId;
use crate::jobs::KnockoutQuestion;
use crate::secret::Secret;

/// The variable that holds the key: 32 random bytes, base64.
pub const KEY_VARIABLE: &str = "IDENTITY_DIGEST_KEY";

const DOMAIN: &str = "talvoro/identity/v1";

type HmacSha256 = Hmac<Sha256>;

/// `u32_be(len(x)) ‖ x`: every input of a digest is length-prefixed, so two different inputs never
/// encode to the same bytes.
fn field(out: &mut Vec<u8>, value: &[u8]) {
    let len = u32::try_from(value.len()).expect("a digest input is shorter than 4 GiB");
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(value);
}

fn hmac(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

/// A keyed digest of an identity key (32 bytes). It is not personal data on its own, but it is
/// still never logged: its `Debug` shows nothing.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest([u8; 32]);

impl Digest {
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn to_array(self) -> [u8; 32] {
        self.0
    }

    /// The digest `bytes` hold, if it is 32 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        <[u8; 32]>::try_from(bytes).ok().map(Self)
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Digest([REDACTED])")
    }
}

/// Why the digest key cannot be used. Never carries the key.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The key is valid but is not the one that made the stored digests (`identity_key_check`).
    /// There is no rotation in this release: running with another key would make an existing tax
    /// ID look free and would hide phone-derived rows from erasure.
    #[error("IDENTITY_DIGEST_KEY is not the key this database was first started with")]
    Mismatch,
    #[error("the identity key check could not be read (is the database migrated?): {0}")]
    Database(#[from] sqlx::Error),
}

/// The organization-independent root of every identity digest. Cloning it is cheap; `Debug` shows
/// nothing.
#[derive(Clone)]
pub struct DigestKeys {
    root: Secret<[u8; 32]>,
}

impl PartialEq for DigestKeys {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.root.expose().ct_eq(other.root.expose()))
    }
}

impl Eq for DigestKeys {}

impl fmt::Debug for DigestKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DigestKeys([REDACTED])")
    }
}

impl DigestKeys {
    /// Reads `IDENTITY_DIGEST_KEY` from the environment and checks it against the database. The
    /// API, every worker and every command that computes an identity digest call this before
    /// they accept work, and get the key from nowhere else.
    pub async fn load(pool: &PgPool) -> Result<Self, KeyError> {
        Self::load_with(pool, env_lookup).await
    }

    /// [`Self::load`] with another variable source (a test's). The check against the database is
    /// the same.
    pub async fn load_with(
        pool: &PgPool,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, KeyError> {
        let keys = Self::parse(&lookup)?;
        keys.check_database(pool).await?;
        Ok(keys)
    }

    /// Reads and validates `IDENTITY_DIGEST_KEY` from `lookup` without touching a database:
    /// the startup configuration check. A missing or malformed key is a [`ConfigError`] that
    /// never carries the value.
    pub fn configured_key(
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<Secret<String>, ConfigError> {
        let raw = Secret::new(
            lookup_var(lookup, KEY_VARIABLE).ok_or(ConfigError::Missing { name: KEY_VARIABLE })?,
        );
        Self::decode(&raw)?;
        Ok(raw)
    }

    fn parse(lookup: &impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        Self::decode(&Self::configured_key(lookup)?)
    }

    fn decode(raw: &Secret<String>) -> Result<Self, ConfigError> {
        let invalid = ConfigError::Invalid { name: KEY_VARIABLE };
        let bytes = Secret::new(
            base64::engine::general_purpose::STANDARD
                .decode(raw.expose().trim())
                .map_err(|_| invalid.clone())?,
        );
        let root = <[u8; 32]>::try_from(bytes.expose().as_slice()).map_err(|_| invalid)?;
        Ok(Self {
            root: Secret::new(root),
        })
    }

    /// Verifies this key against the database the caller will use. The first start writes the
    /// check, and every start compares it in constant time. Concurrent first starts converge
    /// on the stored value.
    pub async fn check_database(&self, pool: &PgPool) -> Result<(), KeyError> {
        let mut message = Vec::new();
        field(&mut message, DOMAIN.as_bytes());
        field(&mut message, b"check");
        let expected = hmac(self.root.expose(), &message);
        sqlx::query(
            "INSERT INTO identity_key_check (singleton, check_value) VALUES (true, $1)
             ON CONFLICT DO NOTHING",
        )
        .bind(&expected[..])
        .execute(pool)
        .await?;
        let stored: Vec<u8> =
            sqlx::query_scalar("SELECT check_value FROM identity_key_check WHERE singleton")
                .fetch_one(pool)
                .await?;
        if bool::from(stored.ct_eq(&expected[..])) {
            Ok(())
        } else {
            Err(KeyError::Mismatch)
        }
    }

    /// `K_org(label)`: a key for one purpose of one organization.
    fn organization_key(&self, label: &str, organization: OrganizationId) -> [u8; 32] {
        let mut message = Vec::new();
        field(&mut message, DOMAIN.as_bytes());
        field(&mut message, label.as_bytes());
        message.extend_from_slice(organization.as_uuid().as_bytes());
        hmac(self.root.expose(), &message)
    }

    /// The digest of an import file's bytes, for the re-import rule (migration importer spec
    /// §6.4). Keyed: the file is candidate data.
    pub fn import_file(&self, organization: OrganizationId, bytes: &[u8]) -> [u8; 32] {
        hmac(&self.organization_key("import-file", organization), bytes)
    }

    /// The digest of the canonical serialization of an import's mapping (ADR 0024 A1).
    pub fn import_mapping(&self, organization: OrganizationId, mapping: &[u8]) -> [u8; 32] {
        hmac(
            &self.organization_key("import-mapping", organization),
            mapping,
        )
    }

    /// The `form_revision` of a job's application form (career-site-and-fast-apply §7.6): a keyed
    /// digest of the knockout questions in order, each with its ID, wording and disqualifying
    /// answer. It is keyed because a plain digest of a few yes-or-no questions could be searched
    /// to learn the answers, which the form never shows.
    pub fn form_revision(
        &self,
        organization: OrganizationId,
        questions: &[KnockoutQuestion],
    ) -> String {
        let canonical = serde_json::to_vec(questions).expect("knockout questions serialize");
        hex::encode(hmac(
            &self.organization_key("form-revision", organization),
            &canonical,
        ))
    }

    /// The digest of a person tax ID: `kind` is the pack's lowercase ASCII kind, `normalized` what
    /// the pack normalized.
    pub fn tax_id_digest(
        &self,
        organization: OrganizationId,
        kind: &str,
        normalized: &str,
    ) -> Digest {
        let mut message = Vec::new();
        field(&mut message, kind.as_bytes());
        field(&mut message, normalized.as_bytes());
        Digest(hmac(
            &self.organization_key("tax-id", organization),
            &message,
        ))
    }

    /// The contact binding of a candidate without an email (offers spec §7.16): a keyed digest of
    /// the other contact keys, each empty when unset. A plain hash of a phone number would be a
    /// lookup table.
    pub fn contact_binding(
        &self,
        organization: OrganizationId,
        phone: Option<&str>,
        tax_id: Option<(&str, &[u8])>,
        linkedin_url: Option<&str>,
    ) -> Digest {
        let mut message = Vec::new();
        field(&mut message, phone.unwrap_or_default().as_bytes());
        field(&mut message, tax_id.map_or("", |(kind, _)| kind).as_bytes());
        field(&mut message, tax_id.map_or(&[][..], |(_, digest)| digest));
        field(&mut message, linkedin_url.unwrap_or_default().as_bytes());
        Digest(hmac(
            &self.organization_key("contact-binding", organization),
            &message,
        ))
    }

    /// The `recipient.tag` of an offer response (offers spec §7.2): it names the recipient frozen
    /// at a submission without carrying a digest of the address.
    pub fn offer_recipient_tag(
        &self,
        organization: OrganizationId,
        offer: uuid::Uuid,
        revision: i32,
        binding: &str,
    ) -> [u8; 16] {
        let mut message = Vec::new();
        field(&mut message, offer.as_bytes());
        field(&mut message, &revision.to_be_bytes());
        field(&mut message, binding.as_bytes());
        let mac = hmac(
            &self.organization_key("offer-recipient", organization),
            &message,
        );
        std::array::from_fn(|index| mac[index])
    }

    /// Whether `stored` is the digest of the key `current` that the candidate holds now: the
    /// check of a portal link or session against the key it proved. A candidate that holds no key
    /// of that kind (`None`) matches nothing.
    pub fn proves_current_key(
        &self,
        organization: OrganizationId,
        kind: ProofKind,
        current: Option<&str>,
        stored: &[u8],
    ) -> bool {
        current.is_some_and(|current| {
            let expected = self.proof_key_digest(organization, kind, current);
            bool::from(expected.as_bytes().ct_eq(stored))
        })
    }

    /// The digest that binds a portal link or session to the key it proved: `normalized` is the
    /// email or the E.164 number as stored.
    pub fn proof_key_digest(
        &self,
        organization: OrganizationId,
        kind: ProofKind,
        normalized: &str,
    ) -> Digest {
        let mut message = Vec::new();
        field(&mut message, kind.as_str().as_bytes());
        field(&mut message, normalized.as_bytes());
        Digest(hmac(
            &self.organization_key("proof-key", organization),
            &message,
        ))
    }

    /// The 6-digit code of a challenge: `u64_be(HMAC(K_org("code"), field(id) ‖ field(nonce))[0..8])
    /// mod 10^6` (ADR 0010 section 5). It is derived when the code is sent and when it is checked,
    /// and never stored.
    pub fn challenge_code(
        &self,
        organization: OrganizationId,
        challenge_id: uuid::Uuid,
        nonce: &[u8],
    ) -> String {
        let mac = self.challenge_mac("code", organization, challenge_id, nonce);
        let value = u64::from_be_bytes(mac[..8].try_into().expect("a MAC has 32 bytes"));
        format!("{:06}", value % 1_000_000)
    }

    /// The handle of a recovery message, derived as the code is, under its own label. The row
    /// stores only the SHA-256 of it.
    pub fn recovery_handle(
        &self,
        organization: OrganizationId,
        challenge_id: uuid::Uuid,
        nonce: &[u8],
    ) -> crate::auth::link_token::LinkToken {
        crate::auth::link_token::LinkToken::from_bytes(self.challenge_mac(
            "recovery-handle",
            organization,
            challenge_id,
            nonce,
        ))
    }

    /// The token of a queued confirmation email's link, derived from the link's ID and the
    /// outbox row's nonce (ADR 0014 A1). Neither row stores it; the link stores its SHA-256.
    pub fn confirmation_token(
        &self,
        organization: OrganizationId,
        link_id: uuid::Uuid,
        nonce: &[u8],
    ) -> crate::auth::link_token::LinkToken {
        crate::auth::link_token::LinkToken::from_bytes(self.challenge_mac(
            "confirmation-link",
            organization,
            link_id,
            nonce,
        ))
    }

    /// Binds one export link to the exact recording attached when the export began.
    pub(crate) fn recording_export_mac(
        &self,
        organization: OrganizationId,
        request: uuid::Uuid,
        interview: uuid::Uuid,
        key: &str,
    ) -> [u8; 32] {
        let mut message = Vec::new();
        field(&mut message, interview.as_bytes());
        field(&mut message, key.as_bytes());
        self.challenge_mac(
            "interview-recording-export",
            organization,
            request,
            &message,
        )
    }

    fn challenge_mac(
        &self,
        label: &str,
        organization: OrganizationId,
        challenge_id: uuid::Uuid,
        nonce: &[u8],
    ) -> [u8; 32] {
        let mut message = Vec::new();
        field(&mut message, challenge_id.as_bytes());
        field(&mut message, nonce);
        hmac(&self.organization_key(label, organization), &message)
    }

    /// A key for tests of digests that must differ by key.
    #[cfg(any(test, feature = "test-support"))]
    pub fn parse_for_tests(encoded: &str) -> Result<Self, ConfigError> {
        let encoded = encoded.to_owned();
        Self::parse(&move |name| (name == KEY_VARIABLE).then(|| encoded.clone()))
    }
}

#[cfg(test)]
mod contact_binding_tests {
    use super::*;

    /// 32 bytes of `0x07`, base64.
    const KEY: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";

    /// The committed vector of the offers spec §7.16, computed outside this code.
    #[test]
    fn the_contact_binding_matches_its_vector_and_changes_with_each_key() {
        let keys = DigestKeys::parse_for_tests(KEY).unwrap();
        let organization = OrganizationId::from_uuid(uuid::Uuid::from_u128(
            0x0000_0000_0000_4000_8000_0000_0000_0001,
        ));
        let binding =
            |phone, tax_id, linkedin| keys.contact_binding(organization, phone, tax_id, linkedin);
        let phone = Some("+15125550100");
        let base = binding(phone, None, None);
        assert_eq!(
            hex::encode(base.as_bytes()),
            "b3b3eb676be41916549907d2bb5e26cb19c7b9bce2383da5316158aee06113b6"
        );
        for other in [
            binding(Some("+15125550101"), None, None),
            binding(phone, Some(("cpf", &[1_u8; 32][..])), None),
            binding(phone, None, Some("https://www.linkedin.com/in/ana")),
        ] {
            assert_ne!(other, base);
        }
        assert_ne!(
            binding(phone, Some(("cpf", &[1_u8; 32][..])), None),
            binding(phone, Some(("cpf", &[2_u8; 32][..])), None),
        );
    }

    /// The committed vector of ADR 0015 A3, computed outside this code.
    #[test]
    fn the_offer_recipient_tag_matches_its_vector_and_changes_with_each_input() {
        let keys = DigestKeys::parse_for_tests(KEY).unwrap();
        let organization = OrganizationId::from_uuid(uuid::Uuid::from_u128(
            0x0000_0000_0000_4000_8000_0000_0000_0001,
        ));
        let offer = uuid::Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0002);
        let binding = "b3b3eb676be41916549907d2bb5e26cb19c7b9bce2383da5316158aee06113b6";
        let tag = keys.offer_recipient_tag(organization, offer, 1, binding);
        assert_eq!(hex::encode(tag), "fd6179f027e4714126a65ca9d41e8ba5");
        for other in [
            keys.offer_recipient_tag(organization, uuid::Uuid::from_u128(3), 1, binding),
            keys.offer_recipient_tag(organization, offer, 2, binding),
            keys.offer_recipient_tag(organization, offer, 1, "other"),
        ] {
            assert_ne!(other, tag);
        }
    }
}
