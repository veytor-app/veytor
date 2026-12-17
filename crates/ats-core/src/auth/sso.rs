//! OIDC sign-in flow values shared by the API and the Enterprise provider (ATS-001 §9.2).

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::hmac;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::auth::link_token::LinkToken;

/// The browser's SSO flow cookie, the only secret in the sign-in flow.
#[derive(Debug)]
pub struct FlowCookie(LinkToken);

impl FlowCookie {
    pub fn generate() -> Self {
        Self(LinkToken::generate())
    }

    pub fn parse(value: &str) -> Option<Self> {
        LinkToken::parse(value).map(Self)
    }

    /// The browser representation, used only to write the flow cookie.
    pub fn expose(&self) -> &str {
        self.0.expose()
    }

    /// The only cookie-derived value stored with the flow.
    pub fn lookup_key(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"veytor-sso-flow\0");
        hash.update(self.expose().as_bytes());
        hash.finalize().into()
    }

    pub fn state(&self) -> String {
        self.derive(b"state")
    }

    pub fn nonce(&self) -> String {
        self.derive(b"nonce")
    }

    pub fn pkce_verifier(&self) -> String {
        self.derive(b"pkce")
    }

    pub fn matches_state(&self, value: &str) -> bool {
        let expected = self.state();
        bool::from(expected.as_bytes().ct_eq(value.as_bytes()))
    }

    fn derive(&self, label: &[u8]) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA256, self.expose().as_bytes());
        URL_SAFE_NO_PAD.encode(hmac::sign(&key, label).as_ref())
    }
}

/// A same-origin destination validated before it can be written to a sign-in flow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedirectPath(String);

/// The proposed redirect is outside the allowed path syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Enter a same-origin path of at most 2048 characters.")]
pub struct InvalidRedirect;

impl RedirectPath {
    pub fn parse(proposed: Option<&str>) -> Result<Self, InvalidRedirect> {
        let value = proposed.unwrap_or("/");
        if !value.starts_with('/')
            || value.starts_with("//")
            || value.chars().count() > 2048
            || value.chars().any(|ch| ch == '\\' || ch.is_control())
        {
            return Err(InvalidRedirect);
        }

        let lower = value.to_ascii_lowercase();
        let path = lower.split(['?', '#']).next().unwrap_or_default();
        if lower.contains("%2f")
            || lower.contains("%5c")
            || path
                .split('/')
                .any(|segment| matches!(segment, "." | ".." | "%2e" | ".%2e" | "%2e." | "%2e%2e"))
        {
            return Err(InvalidRedirect);
        }

        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}
