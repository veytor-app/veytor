//! The candidate's booking credential (interview scheduling spec §7.5, ADR 0023 A5). It is
//! derived, never stored: `base64url(link_id ‖ link_version ‖ HMAC-SHA-256(SCHEDULING_LINK_KEY,
//! label ‖ link_id ‖ link_version))`, with the version as 4 big-endian bytes.
//!
//! Verifying checks the MAC in constant time and reads nothing. Whether the link it names still
//! works is `access::verify`'s to say.

use std::fmt;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq as _;
use uuid::Uuid;

use crate::ids::SchedulingLinkId;

pub const KEY_VARIABLE: &str = "SCHEDULING_LINK_KEY";

const LABEL: &[u8] = b"veytor.scheduling-link.v1\0";
const RECIPIENT_LABEL: &[u8] = b"veytor.scheduling-recipient.v1\0";
/// The link ID and the version.
const NAMED_BYTES: usize = 20;
const MAC_BYTES: usize = 32;
/// The 52 bytes of a token in base64url, so a longer value is refused before it is decoded.
const TOKEN_CHARS: usize = 70;

/// The error names the variable and never its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("SCHEDULING_LINK_KEY must be 32 bytes in base64url, without padding")]
pub struct SchedulingLinkKeyError;

/// `SCHEDULING_LINK_KEY`: 32 bytes. Rotating it ends every open link.
#[derive(Clone)]
pub struct SchedulingLinkKey([u8; 32]);

impl SchedulingLinkKey {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Parses the value of [`KEY_VARIABLE`].
    pub fn parse(value: &str) -> Result<Self, SchedulingLinkKeyError> {
        URL_SAFE_NO_PAD
            .decode(value.trim())
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .map(Self)
            .ok_or(SchedulingLinkKeyError)
    }

    /// `sent_to_digest` (spec §5.5): the keyed digest of the address or number a link was sent
    /// to. Each variable-length input follows its length as a big-endian `u32` (ADR 0023 A5).
    pub fn recipient_digest(&self, link: SchedulingLinkId, kind: &str, key: &str) -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC takes any key length");
        mac.update(RECIPIENT_LABEL);
        mac.update(link.as_uuid().as_bytes());
        for value in [kind, key] {
            let length = u32::try_from(value.len()).unwrap_or(u32::MAX);
            mac.update(&length.to_be_bytes());
            mac.update(value.as_bytes());
        }
        mac.finalize().into_bytes().into()
    }

    /// Whether `link` was sent to `email`, the candidate's current address (spec §7.8).
    pub(super) fn sent_to_email(
        &self,
        link: SchedulingLinkId,
        email: Option<&str>,
        sent_to_digest: Option<&[u8]>,
    ) -> bool {
        let (Some(email), Some(sent)) = (email, sent_to_digest) else {
            return false;
        };
        self.recipient_digest(link, "email", &email.to_lowercase())
            .ct_eq(sent)
            .into()
    }

    fn mac(&self, named: &[u8]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC takes any key length");
        mac.update(LABEL);
        mac.update(named);
        mac
    }
}

impl fmt::Debug for SchedulingLinkKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SchedulingLinkKey([redacted])")
    }
}

/// What a booking link's token names: one version of one link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkToken {
    pub link_id: SchedulingLinkId,
    pub link_version: i32,
}

impl LinkToken {
    pub fn token(&self, key: &SchedulingLinkKey) -> String {
        let mut bytes = self.link_id.as_uuid().as_bytes().to_vec();
        bytes.extend_from_slice(&self.link_version.to_be_bytes());
        let tag = key.mac(&bytes).finalize().into_bytes();
        bytes.extend_from_slice(&tag);
        URL_SAFE_NO_PAD.encode(bytes)
    }

    /// What `token` names, when its MAC holds under `key`.
    pub fn verify(key: &SchedulingLinkKey, token: &str) -> Option<Self> {
        if token.len() > TOKEN_CHARS {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
        let (named, tag) = bytes.split_first_chunk::<NAMED_BYTES>()?;
        if tag.len() != MAC_BYTES {
            return None;
        }
        key.mac(named).verify_slice(tag).ok()?;
        let (id, version) = named.split_first_chunk::<16>()?;
        Some(Self {
            link_id: SchedulingLinkId::from_uuid(Uuid::from_bytes(*id)),
            link_version: i32::from_be_bytes(version.try_into().ok()?),
        })
    }
}
