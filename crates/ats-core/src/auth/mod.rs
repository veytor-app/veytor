//! Authentication and the first organization (spec §7.1, §7.3, §7.10; ADR 0003 §1-§3).
//!
//! - [`sign_in`]: organization slug, email, and password sign-in with login throttling.
//! - [`sessions`]: server-side sessions; looking one up by its cookie token.
//! - [`bootstrap`]: the operator command that creates an organization and its owner.
//! - [`invitations`]: looking up and accepting an invitation by its token.
//! - [`password_reset`]: requesting and confirming a password reset by email.
//! - [`cleanup`]: deletes expired sessions, reset tokens, and throttling windows.
//!
//! The functions that run before the tenant is known are the system-scope functions of
//! ADR 0003 §1; everything after runs in a [`crate::tenancy::TenantTx`].

pub mod access_version;
pub mod account_emails;
pub mod api_keys;
pub mod bootstrap;
pub mod cleanup;
pub mod invitations;
pub mod link_token;
pub mod mcp_keys;
pub mod password;
pub mod password_reset;
pub mod permissions;
pub mod sessions;
pub mod sign_in;
pub mod sso;
pub mod team;
pub mod throttle;
pub mod validate;

use std::time::Duration;

/// A user's organization role (spec §6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OrgRole {
    Owner,
    Admin,
    Member,
}

impl OrgRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "member" => Some(Self::Member),
            _ => None,
        }
    }
}

/// Whether a user may sign in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UserStatus {
    Active,
    Deactivated,
}

impl UserStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Deactivated => "deactivated",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "deactivated" => Some(Self::Deactivated),
            _ => None,
        }
    }
}

/// Session lifetimes (spec §7.3, decision P8). Both are measured on the injectable clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionSettings {
    /// `SESSION_IDLE_TIMEOUT`: a session unused this long ends. Default 12 hours.
    pub idle_timeout: Duration,
    /// `SESSION_ABSOLUTE_TIMEOUT`: a session this old ends, however active. Default 7 days.
    pub absolute_timeout: Duration,
}

impl SessionSettings {
    pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(12 * 60 * 60);
    pub const DEFAULT_ABSOLUTE_TIMEOUT: Duration = Duration::from_secs(7 * 24 * 60 * 60);
    /// The idle expiry is extended at most once per this interval, to avoid a write on every
    /// request.
    pub const EXTEND_INTERVAL: Duration = Duration::from_secs(60);
}

impl Default for SessionSettings {
    fn default() -> Self {
        Self {
            idle_timeout: Self::DEFAULT_IDLE_TIMEOUT,
            absolute_timeout: Self::DEFAULT_ABSOLUTE_TIMEOUT,
        }
    }
}
