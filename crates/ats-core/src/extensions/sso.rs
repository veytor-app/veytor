//! Identity-provider operations supplied by the Enterprise edition (ATS-001 §9.2).

use std::fmt::Debug;

use jiff::Timestamp;

use crate::ai::BoxFuture;
use crate::auth::sso::FlowCookie;
use crate::ids::OrganizationId;

pub type AuthorizationEndpoint = reqwest::Url;

/// The provider implementation composed by the Enterprise binary.
pub trait SsoProvider: Debug + Send + Sync {
    fn allows_private_issuers(&self) -> bool {
        false
    }

    /// Logs the warnings this provider wants at API start, such as an insecure setting.
    fn log_startup_warnings(&self) {}

    /// Whether `organization` may use single sign-on at `now`.
    fn available(&self, organization: OrganizationId, now: Timestamp) -> bool;

    /// Find a validated authorization endpoint. A configuration write always refreshes discovery.
    fn discover<'a>(
        &'a self,
        issuer: &'a str,
        mode: DiscoveryMode,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<AuthorizationEndpoint, DiscoveryError>>;
    /// Exchange one authorization code and verify the resulting identity.
    fn exchange<'a>(
        &'a self,
        request: CodeExchange<'a>,
    ) -> BoxFuture<'a, Result<VerifiedIdentity, ExchangeError>>;
}

/// The input to an OIDC exchange. The code, flow cookie, and secret are never logged.
pub struct CodeExchange<'a> {
    pub issuer: &'a str,
    pub client_id: &'a str,
    pub client_secret: &'a str,
    pub redirect_uri: &'a str,
    pub code: &'a str,
    pub flow_cookie: &'a FlowCookie,
    pub now: Timestamp,
}

/// The email and verification flag from the same verified identity source.
pub struct VerifiedIdentity {
    pub email: Option<String>,
    pub email_verified: Option<bool>,
}

/// Redacted exchange outcomes used by the callback's security log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExchangeError {
    TokenExchangeFailed,
    IdTokenInvalid,
    NonceMismatch,
}

/// Whether to use cached provider metadata or require a fresh discovery document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryMode {
    Cached,
    Refresh,
}

/// Safe reasons the API can report while validating a configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoveryError {
    PrivateAddress,
    Unreachable,
    InvalidDiscovery,
}
