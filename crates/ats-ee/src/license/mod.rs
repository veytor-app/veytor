//! Offline license keys (`docs/specs/enterprise-license.md` §5 and §6).
//!
//! `vtylic1.<payload>.<signature>`: the payload is JSON, the signature Ed25519 over the ASCII
//! bytes `vtylic1.<payload>`, and both segments are canonical base64url without padding.
//! Everything in this file is a pure function of its arguments.

pub mod gate;
pub mod issue;
pub mod keys;

use std::sync::Arc;

use ats_core::extensions::license::{EnterpriseModule, LicenseDetails, RejectReason};
use ats_core::ids::OrganizationId;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::Deserialize;
use uuid::Uuid;

pub use keys::PublicKey;

const PREFIX: &str = "vtylic1";
const MAX_KEY_BYTES: usize = 8 * 1024;
const SIGNATURE_BYTES: usize = 64;

/// A verified license. Expiry is not judged here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct License {
    /// The only organization the license applies to.
    pub organization_id: OrganizationId,
    pub details: Arc<LicenseDetails>,
}

/// Why a key is not a license. Carries the reason code and nothing of the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{}", .0.as_str())]
pub struct LicenseError(pub RejectReason);

const MALFORMED: LicenseError = LicenseError(RejectReason::Malformed);
const BAD_SIGNATURE: LicenseError = LicenseError(RejectReason::BadSignature);
const INVALID_PAYLOAD: LicenseError = LicenseError(RejectReason::InvalidPayload);

/// The segments of a well-formed key.
struct Segments<'a> {
    /// `vtylic1.<payload>`, exactly as it appears in the key.
    signed: &'a str,
    payload: Vec<u8>,
    signature: Vec<u8>,
}

/// Size, shape, and canonical encoding of both segments (spec §6.2 steps 1 and 2).
fn segments(key: &str) -> Result<Segments<'_>, LicenseError> {
    let key = key.trim();
    if key.len() > MAX_KEY_BYTES {
        return Err(MALFORMED);
    }
    let mut parts = key.split('.');
    let (Some(PREFIX), Some(payload), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(MALFORMED);
    };
    let signed = &key[..PREFIX.len() + 1 + payload.len()];
    let decode = |segment: &str| URL_SAFE_NO_PAD.decode(segment).map_err(|_| MALFORMED);
    let payload = decode(payload)?;
    let signature = decode(signature)?;
    if signature.len() != SIGNATURE_BYTES {
        return Err(MALFORMED);
    }
    Ok(Segments {
        signed,
        payload,
        signature,
    })
}

/// Verifies one key against the trusted keys, in the order of spec §6.2. The payload is parsed
/// only after a trusted key's signature verifies.
pub fn verify(key: &str, trusted: &[PublicKey]) -> Result<License, LicenseError> {
    let segments = segments(key)?;
    let signer = trusted
        .iter()
        .find(|trusted| {
            UnparsedPublicKey::new(&ED25519, trusted.bytes())
                .verify(segments.signed.as_bytes(), &segments.signature)
                .is_ok()
        })
        .ok_or(BAD_SIGNATURE)?;
    parse_payload(&segments.payload, signer.is_test())
}

/// The payload of spec §5.2. Unknown members are ignored; every listed member is required, and
/// given once.
#[derive(Deserialize)]
struct Payload {
    license_id: String,
    licensee: String,
    org_id: String,
    tier: String,
    max_seats: u32,
    enabled_modules: Vec<String>,
    issued_at: String,
    expires_at: String,
}

fn parse_payload(bytes: &[u8], test_license: bool) -> Result<License, LicenseError> {
    // A derived struct also accepts a JSON array of its members in order: only an object is a
    // payload.
    let first = bytes.iter().find(|byte| !byte.is_ascii_whitespace());
    if first != Some(&b'{') {
        return Err(INVALID_PAYLOAD);
    }
    let payload: Payload = serde_json::from_slice(bytes).map_err(|_| INVALID_PAYLOAD)?;
    let license_id = uuid(&payload.license_id)?;
    let organization_id = OrganizationId::from_uuid(uuid(&payload.org_id)?);
    if !(1..=200).contains(&payload.licensee.chars().count())
        || !is_name(&payload.tier, 32)
        || !(1..=1_000_000).contains(&payload.max_seats)
        || payload.enabled_modules.len() > 32
        || !payload.enabled_modules.iter().all(|name| is_name(name, 64))
    {
        return Err(INVALID_PAYLOAD);
    }
    let mut names = payload.enabled_modules;
    names.sort_unstable();
    if names.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(INVALID_PAYLOAD);
    }
    let mut enabled_modules: Vec<EnterpriseModule> = Vec::new();
    let mut unsupported_modules = Vec::new();
    for name in names {
        match EnterpriseModule::parse(&name) {
            Some(module) => enabled_modules.push(module),
            None => unsupported_modules.push(name),
        }
    }
    enabled_modules.sort_unstable();
    let issued_at = rfc3339(&payload.issued_at)?;
    let expires_at = rfc3339(&payload.expires_at)?;
    if expires_at <= issued_at {
        return Err(INVALID_PAYLOAD);
    }
    Ok(License {
        organization_id,
        details: Arc::new(LicenseDetails {
            license_id,
            licensee: payload.licensee,
            tier: payload.tier,
            max_seats: payload.max_seats,
            issued_at,
            expires_at,
            enabled_modules,
            unsupported_modules,
            test_license,
        }),
    })
}

/// The hyphenated form only.
fn uuid(value: &str) -> Result<Uuid, LicenseError> {
    if value.len() != 36 {
        return Err(INVALID_PAYLOAD);
    }
    Uuid::try_parse(value).map_err(|_| INVALID_PAYLOAD)
}

/// `^[a-z][a-z0-9_]{0,max-1}$`.
fn is_name(value: &str, max: usize) -> bool {
    value.len() <= max
        && value.starts_with(|c: char| c.is_ascii_lowercase())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// RFC 3339 with an offset. `jiff` alone accepts more of ISO 8601, so the shape is checked first.
fn rfc3339(value: &str) -> Result<Timestamp, LicenseError> {
    let bytes = value.as_bytes();
    let matches = |range: &[u8], pattern: &str| {
        range.len() == pattern.len()
            && range.iter().zip(pattern.bytes()).all(|(&b, p)| match p {
                b'0' => b.is_ascii_digit(),
                b'T' => b.eq_ignore_ascii_case(&b'T'),
                b'+' => b == b'+' || b == b'-',
                p => b == p,
            })
    };
    let (date_time, mut rest) = bytes.split_at_checked(19).ok_or(INVALID_PAYLOAD)?;
    if let Some(fraction) = rest.strip_prefix(b".") {
        let digits = fraction.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return Err(INVALID_PAYLOAD);
        }
        rest = &fraction[digits..];
    }
    if !matches(date_time, "0000-00-00T00:00:00")
        || !(rest.eq_ignore_ascii_case(b"Z") || matches(rest, "+00:00"))
    {
        return Err(INVALID_PAYLOAD);
    }
    value.parse().map_err(|_| INVALID_PAYLOAD)
}

#[cfg(test)]
mod tests {
    /// Spec §6.2: the verifier is pure. The license module's production code, the gate and the
    /// trusted keys included, names no network, file, or clock API.
    #[test]
    fn the_verifier_names_no_network_file_or_clock_api() {
        for (file, source, item) in [
            ("mod.rs", include_str!("mod.rs"), "pub fn verify"),
            ("gate.rs", include_str!("gate.rs"), "impl LicenseGate for"),
            ("issue.rs", include_str!("issue.rs"), "pub fn issue("),
            ("keys.rs", include_str!("keys.rs"), "pub fn production"),
        ] {
            let production = source.split("#[cfg(test)]").next().unwrap_or_default();
            assert!(production.contains(item), "{file}");
            for forbidden in [
                "std::net",
                "std::fs",
                "std::env",
                "std::time",
                "std::io",
                "std::process",
                "tokio",
                "reqwest",
                "File::",
                "Timestamp::now",
                "Zoned",
                "SystemTime",
                "Instant",
                "Clock",
                "include_",
            ] {
                assert!(!production.contains(forbidden), "{file}: {forbidden}");
            }
        }
    }
}
