//! The candidate credentials of an offer (offers spec §7.6; ADR 0015 A3, A7). Each is derived,
//! never stored: `base64url(ids ‖ HMAC-SHA-256(OFFER_LINK_KEY, label ‖ ids))`. Every use has its
//! own label, so a token of one use is invalid for every other. IDs are their 16 bytes, digests
//! their 32 bytes, and integers are big-endian.
//!
//! Verifying checks the MAC in constant time and reads nothing. What the token names (the current
//! link version, the contact binding, the phone, the challenge, and the age of a proof) is for the
//! caller to compare under its locks.

use std::fmt;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use uuid::Uuid;

use crate::ids::{CandidateId, IdentityChallengeId, JobOfferId};

const MAC_BYTES: usize = 32;
/// Longer than any credential of an offer, so a longer value is refused before it is decoded.
const MAX_TOKEN_CHARS: usize = 256;

pub const KEY_VARIABLE: &str = "OFFER_LINK_KEY";

/// The error names the variable and never its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("OFFER_LINK_KEY must be 32 bytes in base64url, without padding")]
pub struct OfferLinkKeyError;

/// `OFFER_LINK_KEY`: 32 bytes. Rotating it ends every open link.
#[derive(Clone)]
pub struct OfferLinkKey([u8; 32]);

impl OfferLinkKey {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Parses the value of [`KEY_VARIABLE`]: 32 bytes in base64url, without padding.
    pub fn parse(value: &str) -> Result<Self, OfferLinkKeyError> {
        URL_SAFE_NO_PAD
            .decode(value.trim())
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .map(Self)
            .ok_or(OfferLinkKeyError)
    }

    fn mac(&self, label: &str, ids: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC takes any key length");
        mac.update(label.as_bytes());
        mac.update(ids);
        mac
    }

    fn seal(&self, label: &str, mut ids: Vec<u8>) -> String {
        let tag = self.mac(label, &ids).finalize().into_bytes();
        ids.extend_from_slice(&tag);
        URL_SAFE_NO_PAD.encode(ids)
    }

    /// The `N` bytes of IDs of a token of `label`, when its MAC holds.
    fn open<const N: usize>(&self, label: &str, token: &str) -> Option<[u8; N]> {
        if token.len() > MAX_TOKEN_CHARS {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
        if bytes.len() != N + MAC_BYTES {
            return None;
        }
        let (ids, tag) = bytes.split_at(N);
        self.mac(label, ids).verify_slice(tag).ok()?;
        ids.try_into().ok()
    }
}

impl fmt::Debug for OfferLinkKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OfferLinkKey([redacted])")
    }
}

/// Reads the next `N` bytes. The caller sized `ids` for every field it takes.
fn take<const N: usize>(ids: &mut &[u8]) -> [u8; N] {
    let (field, rest) = ids.split_first_chunk().expect("a sized credential");
    *ids = rest;
    *field
}

fn uuid(ids: &mut &[u8]) -> Uuid {
    Uuid::from_bytes(take(ids))
}

/// The token of the offer link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfferLink {
    pub offer_id: JobOfferId,
    pub link_version: i32,
}

impl OfferLink {
    const LABEL: &str = "offer-link";

    pub fn token(&self, key: &OfferLinkKey) -> String {
        let mut ids = self.offer_id.as_uuid().as_bytes().to_vec();
        ids.extend_from_slice(&self.link_version.to_be_bytes());
        key.seal(Self::LABEL, ids)
    }

    pub fn verify(key: &OfferLinkKey, token: &str) -> Option<Self> {
        let ids: [u8; 20] = key.open(Self::LABEL, token)?;
        let mut ids = &ids[..];
        Some(Self {
            offer_id: JobOfferId::from_uuid(uuid(&mut ids)),
            link_version: i32::from_be_bytes(take(&mut ids)),
        })
    }
}

/// The entry credential of a phone-bound version. It proves nothing by itself.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PhoneEntry {
    pub offer_id: JobOfferId,
    pub link_version: i32,
    /// The keyed digest of the phone the offer is bound to.
    pub phone_digest: [u8; 32],
}

impl PhoneEntry {
    const LABEL: &str = "offer-phone-entry";

    pub fn token(&self, key: &OfferLinkKey) -> String {
        let mut ids = self.offer_id.as_uuid().as_bytes().to_vec();
        ids.extend_from_slice(&self.link_version.to_be_bytes());
        ids.extend_from_slice(&self.phone_digest);
        key.seal(Self::LABEL, ids)
    }

    pub fn verify(key: &OfferLinkKey, token: &str) -> Option<Self> {
        let ids: [u8; 52] = key.open(Self::LABEL, token)?;
        let mut ids = &ids[..];
        Some(Self {
            offer_id: JobOfferId::from_uuid(uuid(&mut ids)),
            link_version: i32::from_be_bytes(take(&mut ids)),
            phone_digest: take(&mut ids),
        })
    }
}

/// The proof grant that a correct code earns.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PhoneProof {
    pub offer_id: JobOfferId,
    pub link_version: i32,
    pub candidate_id: CandidateId,
    /// The candidate's contact binding, as its 32 bytes.
    pub contact_binding: [u8; 32],
    pub phone_digest: [u8; 32],
    pub challenge_id: IdentityChallengeId,
    /// Microseconds since the Unix epoch.
    pub issued_at_micros: i64,
}

impl PhoneProof {
    const LABEL: &str = "offer-phone-proof";

    pub fn token(&self, key: &OfferLinkKey) -> String {
        let mut ids = self.offer_id.as_uuid().as_bytes().to_vec();
        ids.extend_from_slice(&self.link_version.to_be_bytes());
        ids.extend_from_slice(self.candidate_id.as_uuid().as_bytes());
        ids.extend_from_slice(&self.contact_binding);
        ids.extend_from_slice(&self.phone_digest);
        ids.extend_from_slice(self.challenge_id.as_uuid().as_bytes());
        ids.extend_from_slice(&self.issued_at_micros.to_be_bytes());
        key.seal(Self::LABEL, ids)
    }

    pub fn verify(key: &OfferLinkKey, token: &str) -> Option<Self> {
        let ids: [u8; 124] = key.open(Self::LABEL, token)?;
        let mut ids = &ids[..];
        Some(Self {
            offer_id: JobOfferId::from_uuid(uuid(&mut ids)),
            link_version: i32::from_be_bytes(take(&mut ids)),
            candidate_id: CandidateId::from_uuid(uuid(&mut ids)),
            contact_binding: take(&mut ids),
            phone_digest: take(&mut ids),
            challenge_id: IdentityChallengeId::from_uuid(uuid(&mut ids)),
            issued_at_micros: i64::from_be_bytes(take(&mut ids)),
        })
    }
}
