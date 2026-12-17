//! Identity-provider operations supplied by the Enterprise edition (ATS-001 §9.2).

use std::fmt::Debug;

use jiff::Timestamp;

use crate::ai::BoxFuture;

pub type AuthorizationEndpoint = reqwest::Url;

/// The provider implementation composed by the Enterprise binary.
pub trait SsoProvider: Debug + Send + Sync {
    fn allows_private_issuers(&self) -> bool {
        false
    }

    /// Find a validated authorization endpoint. A configuration write always refreshes discovery.
    fn discover<'a>(
        &'a self,
        issuer: &'a str,
        mode: DiscoveryMode,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<AuthorizationEndpoint, DiscoveryError>>;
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
