//! The calendar provider contract (spec §7.2, ADR 0023 A1). [`CalendarProvider`] is the only
//! path to a calendar provider.
//!
//! No method runs under a lock or inside a transaction. Every implementation ends each call,
//! token refresh included, within [`CALL_DEADLINE`] and reports a call it cannot finish in that
//! time as [`CalendarError::Retryable`]. No error carries a provider's text, and no `Debug`
//! output here shows a token, a code, a title, or an address.

pub mod adapters;
mod id_token;
mod oauth;

pub use oauth::{
    AccessGrant, OAuthClient, ProviderSettings, SetupError, TokenError, code_challenge,
};

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::Timestamp;
use reqwest::Url;

use crate::ai::BoxFuture;
use crate::ids::{CalendarConnectionId, ScheduledEventId};
use crate::secret::Secret;

/// The deadline of one trait call, token refresh included.
pub const CALL_DEADLINE: Duration = Duration::from_secs(5);

/// Which provider a connection belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProviderKind {
    Google,
    Microsoft,
    /// The provider of test builds.
    #[cfg(feature = "test-support")]
    Fake,
}

impl ProviderKind {
    /// The value stored in `calendar_connections.provider`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Microsoft => "microsoft",
            #[cfg(feature = "test-support")]
            Self::Fake => "fake",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "google" => Some(Self::Google),
            "microsoft" => Some(Self::Microsoft),
            #[cfg(feature = "test-support")]
            "fake" => Some(Self::Fake),
            _ => None,
        }
    }
}

/// Why a connection needs the user to connect again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconnectReason {
    TokenRevoked,
    ScopeMissing,
}

impl ReconnectReason {
    /// The value stored in `calendar_connections.status_reason`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TokenRevoked => "token_revoked",
            Self::ScopeMissing => "scope_missing",
        }
    }
}

/// How a provider call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CalendarError {
    /// The same call may succeed later.
    #[error("the calendar provider did not answer; try again")]
    Retryable,
    /// The connection is set to `needs_reconnect`, only while its `revision` is still the one of
    /// the refused token.
    #[error("the calendar connection must be made again ({})", .reason.as_str())]
    NeedsReconnect { reason: ReconnectReason },
    /// Retrying cannot help. `code` is one of Veytor's own fixed codes.
    #[error("the calendar provider refused the call ({code})")]
    Permanent { code: &'static str },
}

/// A half-open span of time, `start` included and `end` excluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Interval {
    pub start: Timestamp,
    pub end: Timestamp,
}

impl Interval {
    pub fn overlaps(&self, other: &Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}

/// What the authorization page is asked for (authorization code flow with PKCE, `S256`). The
/// adapter adds its client ID and scopes.
#[derive(Debug, Clone)]
pub struct AuthorizationRequest {
    pub state: Secret<String>,
    pub nonce: Secret<String>,
    /// The base64url SHA-256 of the verifier.
    pub code_challenge: String,
    pub redirect_uri: String,
}

/// The exchange of an authorization code.
#[derive(Debug, Clone)]
pub struct CodeExchange {
    pub code: Secret<String>,
    pub code_verifier: Secret<String>,
    /// The ID token must carry this value.
    pub nonce: Secret<String>,
    pub redirect_uri: String,
    /// The injectable clock's reading, for the ID token's `exp` and `iat`.
    pub now: Timestamp,
}

/// What an exchange granted, from a verified ID token and the token answer.
#[derive(Clone, PartialEq, Eq)]
pub struct Grant {
    pub refresh_token: Secret<String>,
    /// As the provider granted them. An adapter refuses a grant without its required scopes as
    /// [`CalendarError::Permanent`] with the code `scope_missing`.
    pub granted_scopes: Vec<String>,
    pub account_email: Option<String>,
    /// The provider's stable identity of the account.
    pub provider_account_id: String,
}

impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Grant")
            .field("granted_scopes", &self.granted_scopes)
            .finish_non_exhaustive()
    }
}

/// The decrypted credential of one connection, for one call.
///
/// A provider may answer a token refresh with a new refresh token. The implementation puts it
/// here as soon as it has it, so it survives a call that fails afterwards or is dropped at its
/// deadline. After **every** call, whatever its result, the caller takes it with
/// [`take_rotated_token`](Self::take_rotated_token) and stores it (spec §7.2).
#[derive(Debug, Clone)]
pub struct Credential {
    pub connection_id: CalendarConnectionId,
    /// The stored token's version: a cached access token belongs to one version.
    pub token_version: i64,
    pub refresh_token: Secret<String>,
    rotated: Arc<Mutex<Option<Secret<String>>>>,
}

impl Credential {
    pub fn new(
        connection_id: CalendarConnectionId,
        token_version: i64,
        refresh_token: Secret<String>,
    ) -> Self {
        Self {
            connection_id,
            token_version,
            refresh_token,
            rotated: Arc::default(),
        }
    }

    /// For implementations: records the refresh token that replaces this one.
    pub fn rotate(&self, token: Secret<String>) {
        *self.rotated.lock().unwrap_or_else(PoisonError::into_inner) = Some(token);
    }

    /// The new refresh token, once, if a call rotated it.
    pub fn take_rotated_token(&self) -> Option<Secret<String>> {
        self.rotated
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

/// An event to create on the primary calendar, with a video meeting.
#[derive(Clone, PartialEq, Eq)]
pub struct NewEvent {
    /// The idempotency key of the create, and what [`CalendarProvider::find_event`] looks for.
    pub scheduled_event_id: ScheduledEventId,
    pub title: String,
    /// With the title, the whole description of the event.
    pub organization_name: String,
    pub starts_at: Timestamp,
    pub ends_at: Timestamp,
    /// The only attendee besides the organizer.
    pub attendee_email: Option<String>,
}

impl fmt::Debug for NewEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewEvent")
            .field("scheduled_event_id", &self.scheduled_event_id)
            .field("starts_at", &self.starts_at)
            .field("ends_at", &self.ends_at)
            .finish_non_exhaustive()
    }
}

/// The provider's own ID of an event.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderEventId(pub String);

/// An event that exists at the provider.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderEvent {
    pub id: ProviderEventId,
    /// `None` while the provider has not made the video link yet (ADR 0023 A1).
    pub join_url: Option<String>,
}

impl fmt::Debug for ProviderEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderEvent")
            .field("id", &self.id)
            .field("has_join_url", &self.join_url.is_some())
            .finish()
    }
}

/// A calendar provider. One instance serves every connection of its kind.
pub trait CalendarProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;

    /// The address the user's browser is sent to.
    fn authorization_url(&self, request: &AuthorizationRequest) -> Url;

    /// Exchanges the code and verifies the ID token. No refresh token in the answer, or an ID
    /// token that fails a check, is an error.
    fn exchange_code<'a>(
        &'a self,
        exchange: &'a CodeExchange,
    ) -> BoxFuture<'a, Result<Grant, CalendarError>>;

    /// The busy intervals of the primary calendar that overlap `window`. An answer that reports
    /// an error for the calendar, or lacks it, is a failure, never "no busy time".
    fn free_busy<'a>(
        &'a self,
        credential: &'a Credential,
        window: Interval,
    ) -> BoxFuture<'a, Result<Vec<Interval>, CalendarError>>;

    /// Creates the event, or returns the one already created for the same scheduled event ID.
    fn create_event<'a>(
        &'a self,
        credential: &'a Credential,
        event: &'a NewEvent,
    ) -> BoxFuture<'a, Result<ProviderEvent, CalendarError>>;

    /// The event created for `scheduled_event_id`, if it exists and is not cancelled.
    fn find_event<'a>(
        &'a self,
        credential: &'a Credential,
        scheduled_event_id: ScheduledEventId,
    ) -> BoxFuture<'a, Result<Option<ProviderEvent>, CalendarError>>;

    /// Cancels the event and lets the provider tell the attendee. An event that is already gone
    /// counts as done.
    fn delete_event<'a>(
        &'a self,
        credential: &'a Credential,
        event: &'a ProviderEventId,
    ) -> BoxFuture<'a, Result<(), CalendarError>>;

    /// Removes the event for erasure, as silently as the provider allows (spec §7.10). An event
    /// that is already gone counts as done.
    fn purge_event<'a>(
        &'a self,
        credential: &'a Credential,
        event: &'a ProviderEventId,
    ) -> BoxFuture<'a, Result<(), CalendarError>>;

    /// Revokes the refresh token, best effort. Does nothing where the provider has no way to.
    fn revoke<'a>(&'a self, credential: &'a Credential)
    -> BoxFuture<'a, Result<(), CalendarError>>;
}
