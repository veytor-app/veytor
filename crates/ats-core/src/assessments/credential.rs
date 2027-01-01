//! The assessment link authenticates one issuance (ADR 0013 A1).
//! Only the submission ID and version are persisted. The credential stays in memory.

use std::fmt;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use uuid::Uuid;
use zeroize::Zeroize;

pub const KEY_VARIABLE: &str = "ASSESSMENT_LINK_KEY";
const GENERATION: i64 = 1;
const PAYLOAD_BYTES: usize = 16 + 4 + 8;
const TOKEN_CHARS: usize = 80;

#[derive(Debug, thiserror::Error)]
#[error("ASSESSMENT_LINK_KEY must be 32 bytes in base64url, without padding")]
pub struct InvalidLinkKey;

#[derive(Clone)]
pub struct AssessmentLinkKey([u8; 32]);

impl Drop for AssessmentLinkKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for AssessmentLinkKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AssessmentLinkKey([redacted])")
    }
}

/// Only successful MAC verification can construct a value for the scope lookup.
pub struct VerifiedCredential {
    submission_id: Uuid,
    link_version: i32,
}

impl VerifiedCredential {
    pub fn submission_id(&self) -> Uuid {
        self.submission_id
    }

    pub fn link_version(&self) -> i32 {
        self.link_version
    }
}

impl AssessmentLinkKey {
    pub fn parse(value: &str) -> Result<Self, InvalidLinkKey> {
        if value.len() != 43 {
            return Err(InvalidLinkKey);
        }
        let mut key = Self([0; 32]);
        URL_SAFE_NO_PAD
            .decode_slice(value, &mut key.0)
            .map_err(|_| InvalidLinkKey)?;
        Ok(key)
    }

    fn mac(&self, payload: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC accepts any key length");
        mac.update(b"assessment-link");
        mac.update(payload);
        mac
    }

    pub fn issue(&self, submission_id: Uuid, link_version: i32) -> String {
        let mut bytes = Vec::with_capacity(PAYLOAD_BYTES + 32);
        bytes.extend_from_slice(submission_id.as_bytes());
        bytes.extend_from_slice(&link_version.to_be_bytes());
        bytes.extend_from_slice(&GENERATION.to_be_bytes());
        bytes.extend_from_slice(&self.mac(&bytes).finalize().into_bytes());
        URL_SAFE_NO_PAD.encode(bytes)
    }

    pub fn verify(&self, token: &str) -> Option<VerifiedCredential> {
        if token.len() != TOKEN_CHARS {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
        let (payload, tag) = bytes.split_first_chunk::<PAYLOAD_BYTES>()?;
        self.mac(payload).verify_slice(tag).ok()?;
        let (id, rest) = payload.split_first_chunk::<16>()?;
        let (version, generation) = rest.split_first_chunk::<4>()?;
        let link_version = i32::from_be_bytes(*version);
        if generation != GENERATION.to_be_bytes() || link_version < 1 {
            return None;
        }
        Some(VerifiedCredential {
            submission_id: Uuid::from_bytes(*id),
            link_version,
        })
    }
}
