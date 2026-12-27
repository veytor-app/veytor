//! OIDC sign-in flow values shared by the API and the Enterprise provider (ATS-001 §9.2).

mod flow;

pub use flow::{ConsumedFlow, FLOW_LIFETIME, SignInFlow, StartConfiguration, start_configuration};

use std::collections::BTreeSet;
use std::net::IpAddr;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use ring::hmac;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::auth::link_token::LinkToken;
use crate::ids::OrganizationId;
use crate::secret::Secret;
use crate::secrets::SecretContext;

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

    pub fn pkce_challenge(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(self.pkce_verifier().as_bytes()))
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

/// An organization's proposed OIDC configuration. The client secret is write-only.
#[derive(Debug, Clone)]
pub struct OidcConfiguration {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Option<Secret<String>>,
    pub allowed_email_domains: Vec<String>,
    pub enabled: bool,
}

/// A configuration validation failure, without any submitted value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ConfigurationError {
    #[error(
        "Enter an absolute HTTPS issuer URL of at most 2048 characters without credentials, a query, or a fragment."
    )]
    IssuerInvalidUrl,
    #[error("Enter a client ID of 1 to 255 characters without control characters.")]
    ClientIdInvalid,
    #[error("Enter a client secret of 1 to 1024 characters.")]
    ClientSecretInvalid,
    #[error("Enter the client secret when setting up OIDC or changing the issuer or client ID.")]
    ClientSecretRequired,
    #[error("Enter at least one allowed email domain.")]
    DomainsRequired,
    #[error("Enter at most 20 distinct allowed email domains.")]
    DomainsTooMany,
    #[error("Enter an ASCII DNS name with at least two labels and no wildcard.")]
    DomainInvalid(usize),
}

impl OidcConfiguration {
    /// Validate input syntax and the secret requirement against the stored issuer and client ID.
    /// The provider's address and discovery document must still be checked before saving.
    pub fn validate(
        mut self,
        stored_identity: Option<(&str, &str)>,
        allow_private_issuers: bool,
    ) -> Result<Self, ConfigurationError> {
        self.issuer = self.issuer.trim().to_owned();
        validate_issuer(&self.issuer, allow_private_issuers)?;
        if !(1..=255).contains(&self.client_id.chars().count())
            || self.client_id.chars().any(char::is_control)
        {
            return Err(ConfigurationError::ClientIdInvalid);
        }
        match &self.client_secret {
            Some(secret) if !(1..=1024).contains(&secret.expose().chars().count()) => {
                return Err(ConfigurationError::ClientSecretInvalid);
            }
            None if stored_identity != Some((&self.issuer, &self.client_id)) => {
                return Err(ConfigurationError::ClientSecretRequired);
            }
            _ => {}
        }

        let mut seen = BTreeSet::new();
        let mut domains = Vec::new();
        for (index, raw) in self.allowed_email_domains.iter().enumerate() {
            let raw = raw.trim();
            let domain = raw.strip_suffix('.').unwrap_or(raw).to_ascii_lowercase();
            if !valid_domain(&domain) {
                return Err(ConfigurationError::DomainInvalid(index));
            }
            if seen.insert(domain.clone()) {
                domains.push(domain);
            }
        }
        match domains.len() {
            0 => Err(ConfigurationError::DomainsRequired),
            1..=20 => {
                self.allowed_email_domains = domains;
                Ok(self)
            }
            _ => Err(ConfigurationError::DomainsTooMany),
        }
    }
}

fn validate_issuer(value: &str, allow_private_issuers: bool) -> Result<(), ConfigurationError> {
    let invalid = ConfigurationError::IssuerInvalidUrl;
    let (_, tail) = value.split_once("://").ok_or(invalid)?;
    let authority = tail.split(['/', '?', '#']).next().ok_or(invalid)?;
    if authority.is_empty()
        || authority.contains('@')
        || value.chars().count() > 2048
        || value.chars().any(|ch| ch == '\\' || ch.is_control())
    {
        return Err(invalid);
    }

    let url = Url::parse(value).map_err(|_| invalid)?;
    let host = url.host_str().ok_or(invalid)?;
    let loopback = host.trim_end_matches('.') == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback());
    let valid_scheme =
        url.scheme() == "https" || (url.scheme() == "http" && allow_private_issuers && loopback);
    if valid_scheme && url.query().is_none() && url.fragment().is_none() {
        Ok(())
    } else {
        Err(invalid)
    }
}

fn valid_domain(domain: &str) -> bool {
    domain.len() <= 253
        && domain.contains('.')
        && domain.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// The authenticated encryption context for an organization's stored client secret.
pub fn client_secret_context(organization_id: OrganizationId) -> SecretContext {
    SecretContext {
        organization_id,
        table: "sso_oidc_configurations",
        column: "client_secret_ciphertext",
        row_id: None,
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_stored_key_and_the_sent_values_are_fixed() {
        let cookie = FlowCookie::parse("AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM").unwrap();
        assert_eq!(
            hex::encode(cookie.lookup_key()),
            "8da442f3757adc948b13a9d99e66fa37364ff1f42a580ea1f0da685a61311150"
        );
        assert_eq!(
            cookie.state(),
            "B8ZEVN04GcJgjt4_rPn0QIDlEt7HMDnjj12RkHUGU3g"
        );
        assert_eq!(
            cookie.nonce(),
            "8-a9yowkLXCp3q6DqN0uMl7IrFc7QNlLN-wzj2Z7Pjg"
        );
        assert_eq!(
            cookie.pkce_challenge(),
            "Arhck1UYIL7mfNTPZ4egq966f5FRY7HZux_tHgxmYdA"
        );
    }
}
