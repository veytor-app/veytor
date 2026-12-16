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
mod tax_id;
#[cfg(test)]
mod tests;

pub use digest::{Digest, DigestKeys, KEY_VARIABLE, KeyError};
pub use linkedin::{LinkedinError, normalize_linkedin_url};
pub use phone::{PhoneError, normalize_phone};
pub use tax_id::{PersonTaxId, normalize_person_tax_id};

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
