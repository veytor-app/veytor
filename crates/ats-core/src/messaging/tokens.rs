//! The credentials a screening message carries (spec §6.2, §7.13, ADR 0018 A9): the answer
//! page's token and the payloads of the WhatsApp opening's quick-reply buttons. Both are derived
//! from the session ID when a message is sent; nothing stores them.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::session::Digit;
use crate::config::{ConfigError, lookup_var};
use crate::secret::Secret;

pub const KEY_VARIABLE: &str = "SCREENING_PAGE_TOKEN_KEY";

#[derive(Debug, Clone)]
pub struct PageTokenKey(Secret<[u8; 32]>);

impl PageTokenKey {
    /// An absent key leaves screening messaging unconfigured. An invalid value is a
    /// configuration error.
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
        let key = <[u8; 32]>::try_from(bytes.expose().as_slice()).map_err(|_| invalid)?;
        Ok(Some(Self(Secret::new(key))))
    }

    fn mac(&self, domain: &[u8], session: Uuid, suffix: &[u8]) -> [u8; 32] {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(self.0.expose()).expect("HMAC accepts a 256-bit key");
        mac.update(domain);
        mac.update(session.as_bytes());
        mac.update(suffix);
        mac.finalize().into_bytes().into()
    }

    /// `base64url(session_id ‖ HMAC("screening-page" ‖ session_id))`.
    pub fn page_token(&self, session: Uuid) -> Secret<String> {
        let mut bytes = session.as_bytes().to_vec();
        bytes.extend_from_slice(&self.mac(b"screening-page", session, b""));
        Secret::new(URL_SAFE_NO_PAD.encode(bytes))
    }

    /// The session a page token was derived from, when its MAC verifies (constant time).
    pub fn verify_page_token(&self, token: &str) -> Option<Uuid> {
        let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
        let (session, mac) = bytes.split_at_checked(16)?;
        let session = Uuid::from_slice(session).ok()?;
        bool::from(mac.ct_eq(&self.mac(b"screening-page", session, b""))).then_some(session)
    }

    /// `base64url(HMAC("screening-choice" ‖ session_id ‖ digit))`, the digit as ASCII.
    pub fn choice_payload(&self, session: Uuid, digit: Digit) -> Secret<String> {
        Secret::new(URL_SAFE_NO_PAD.encode(self.choice_mac(session, digit)))
    }

    /// The digit a button payload of this session carries, compared in constant time.
    pub fn verify_choice(&self, session: Uuid, payload: &str) -> Option<Digit> {
        let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
        [Digit::One, Digit::Two]
            .into_iter()
            .find(|digit| bool::from(bytes.ct_eq(&self.choice_mac(session, *digit))))
    }

    fn choice_mac(&self, session: Uuid, digit: Digit) -> [u8; 32] {
        let ascii: &[u8] = match digit {
            Digit::One => b"1",
            Digit::Two => b"2",
        };
        self.mac(b"screening-choice", session, ascii)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> PageTokenKey {
        PageTokenKey(Secret::new([byte; 32]))
    }

    #[test]
    fn a_token_verifies_only_for_its_session_and_key() {
        let session = Uuid::new_v4();
        let token = key(1).page_token(session);
        assert_eq!(key(1).verify_page_token(token.expose()), Some(session));
        assert_eq!(key(2).verify_page_token(token.expose()), None);
        assert_eq!(key(1).verify_page_token("short"), None);
        let other = key(1).page_token(Uuid::new_v4());
        let forged = format!("{}{}", &token.expose()[..22], &other.expose()[22..]);
        assert_eq!(key(1).verify_page_token(&forged), None);

        let payload = key(1).choice_payload(session, Digit::One);
        assert_eq!(
            key(1).verify_choice(session, payload.expose()),
            Some(Digit::One)
        );
        assert_eq!(key(1).verify_choice(Uuid::new_v4(), payload.expose()), None);
        assert_eq!(key(1).verify_choice(session, "1"), None);
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_sent_tokens_are_fixed() {
        let key = PageTokenKey(Secret::new([7; 32]));
        let session = Uuid::from_u128(1);
        assert_eq!(
            key.page_token(session).expose(),
            "AAAAAAAAAAAAAAAAAAAAAbIZrRyG9WH1ORv-aVIQYrY0RwnewPnKXmavPyd8qsUu"
        );
        assert_eq!(
            key.choice_payload(session, Digit::One).expose(),
            "tjl3KE8r9TA1tB3_3q9AgiY5U9QWBpmjUkTKV0z-vno"
        );
    }
}
