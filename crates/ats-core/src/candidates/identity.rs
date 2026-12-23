//! A candidate's four identity keys (ADR 0010 sections 1, 2 and 6): the one normalized form of
//! each, and the keyed digests that stand for a tax ID and for a proof of control.
//!
//! Every key is normalized once, here, before any comparison, lookup or store; the database holds
//! only normalized values. Each normalizer is pure and idempotent. Keys are personal data: no type
//! in this module shows one in `Debug` (REL-08).
//!
//! The digest key is [`DigestKeys`]. Its only constructor is [`DigestKeys::load`] (and
//! [`DigestKeys::load_with`] for a test's variable source), which checks the key against the
//! database before it returns, so no process computes a digest under a key that did not make the
//! stored ones.

mod digest;
mod linkedin;
mod phone;
mod resolve;
mod tax_id;
#[cfg(test)]
mod tests;

pub use digest::{Digest, DigestKeys, KEY_VARIABLE, KeyError};
pub use linkedin::{LinkedinError, normalize_linkedin_url};
pub use phone::{PhoneError, normalize_phone};
pub use resolve::{Decision, Holder, IdentityValues, identity_mismatch, resolve};
pub use tax_id::{PersonTaxId, normalize_person_tax_id};

use crate::country_packs::{CountryCode, CountryPackRegistry, TaxIdSubject};
use crate::ids::OrganizationId;

use super::MAX_EMAIL_CHARS;

/// The four identity keys of a candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum KeyKind {
    Email,
    Phone,
    TaxId,
    LinkedinUrl,
}

impl KeyKind {
    pub const ALL: [Self; 4] = [Self::Email, Self::Phone, Self::TaxId, Self::LinkedinUrl];

    /// The stable name used in the API and in the audit trail.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Phone => "phone",
            Self::TaxId => "tax_id",
            Self::LinkedinUrl => "linkedin_url",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// The keys a portal credential can prove control of (ADR 0010 section 4): a tax ID and a
/// profile URL are never proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProofKind {
    Email,
    Phone,
}

impl ProofKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Phone => "phone",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "email" => Some(Self::Email),
            "phone" => Some(Self::Phone),
            _ => None,
        }
    }
}

/// The email's normalized form: [`crate::auth::validate::email`], at most 254 characters.
pub fn normalize_email(input: &str) -> Option<String> {
    crate::auth::validate::email(input)
        .ok()
        .filter(|email| email.chars().count() <= MAX_EMAIL_CHARS)
}

/// A key typed in full, as each normalizer reads it (ADR 0010 section 8). A field is `None` when
/// the text is not that kind of key.
#[derive(Clone, PartialEq, Eq)]
pub struct LookupQuery {
    pub email: Option<String>,
    pub phone: Option<String>,
    pub linkedin_url: Option<String>,
    /// One digest for each person tax ID kind of any pack that accepts the text.
    pub tax_id_digests: Vec<Digest>,
}

impl std::fmt::Debug for LookupQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LookupQuery([REDACTED])")
    }
}

impl LookupQuery {
    /// Tries `text` against every normalizer. A national phone number is read in
    /// `default_country` (the unit's). There is no partial match: a text that is not a full key
    /// of a kind is no query of that kind.
    pub fn parse(
        text: &str,
        default_country: CountryCode,
        organization: OrganizationId,
        keys: &DigestKeys,
    ) -> Self {
        let mut tax_id_digests = Vec::new();
        for pack in CountryPackRegistry::packs() {
            let Some(country) = pack.countries().first().copied() else {
                continue;
            };
            for kind in pack.tax_id_kinds(country) {
                if kind.subject() != TaxIdSubject::Person {
                    continue;
                }
                if let Ok(valid) = normalize_person_tax_id(country, kind.as_str(), text) {
                    let digest =
                        keys.tax_id_digest(organization, valid.kind().as_str(), valid.normalized());
                    if !tax_id_digests.contains(&digest) {
                        tax_id_digests.push(digest);
                    }
                }
            }
        }
        Self {
            email: normalize_email(text),
            phone: normalize_phone(text, Some(default_country)).ok(),
            linkedin_url: normalize_linkedin_url(text).ok(),
            tax_id_digests,
        }
    }
}
