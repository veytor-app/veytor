//! The authentication of WhatsApp webhooks (spec §7.6). Every comparison here is constant time:
//! `ring::hmac::verify` for the body signature and `subtle` for the handshake token. A test reads
//! this file and refuses the equality operators.

use ring::hmac;
use subtle::ConstantTimeEq;

use crate::secret::Secret;

const PREFIX: &str = "sha256=";

/// Whether `header`, the value of `X-Hub-Signature-256`, is the app secret's HMAC-SHA256 of the
/// raw body: `sha256=` and 64 hexadecimal digits of either case.
#[must_use]
pub fn verify_signature(app_secret: &Secret<String>, body: &[u8], header: Option<&[u8]>) -> bool {
    let Some(digits) = header.and_then(|value| value.strip_prefix(PREFIX.as_bytes())) else {
        return false;
    };
    let mut signature = [0; 32];
    if hex::decode_to_slice(digits, &mut signature).is_err() {
        return false;
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, app_secret.expose().as_bytes());
    hmac::verify(&key, body, &signature).is_ok()
}

/// Whether `submitted`, the `hub.verify_token` of the subscription handshake, is the account's.
#[must_use]
pub fn verify_token_matches(stored: &Secret<String>, submitted: &str) -> bool {
    bool::from(stored.expose().as_bytes().ct_eq(submitted.as_bytes()))
}

#[cfg(test)]
mod tests;
