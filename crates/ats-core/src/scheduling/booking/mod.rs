//! Scheduling links, booked interviews, and their reminders (interview scheduling spec §5.5 to
//! §5.7).

pub mod access;
pub mod allocation;
pub mod book;
pub mod calendar_file;
pub mod change;
pub mod delivery;
pub mod end;
pub mod jobs;
pub mod link;
pub mod links;
pub mod messages;
pub mod messaging;
pub(crate) mod notices;
pub mod offer;
pub(crate) mod privacy;
pub mod reminders;
pub mod state;
pub mod sweep;
pub mod sync;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// A closed set stored as text, with the same words on the wire.
///
/// Each word is captured as `tt`: utoipa reads a `serde(rename)` only from a bare literal token,
/// and publishes the Rust name of a variant whose word is captured as `literal`.
macro_rules! stored {
    ($(
        $(#[$doc:meta])*
        $name:ident { $($variant:ident = $text:tt),+ $(,)? }
    )+) => {$(
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
        pub enum $name {
            $(#[serde(rename = $text)] $variant,)+
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// The stored value.
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)+
                }
            }

            pub fn parse(value: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|known| known.as_str() == value)
            }
        }
    )+};
}

stored! {
    SchedulingLinkStatus {
        Open = "open", Booked = "booked", Cancelled = "cancelled", Expired = "expired",
        Completed = "completed",
    }
    SchedulingLinkCancelReason {
        Staff = "staff", Candidate = "candidate", CandidateErased = "candidate_erased",
    }
    /// How the current issuance of a link reaches the candidate.
    InvitationChannel {
        Email = "email", Whatsapp = "whatsapp", Sms = "sms", Shared = "shared", None = "none",
    }
    InvitationDelivery {
        Pending = "pending", Sending = "sending", Sent = "sent", Failed = "failed",
        RecipientChanged = "recipient_changed", NoChannel = "no_channel", Shared = "shared",
    }
    ScheduledEventStatus {
        Confirmed = "confirmed", Cancelled = "cancelled",
    }
    ScheduledEventCancelReason {
        Candidate = "candidate", Rescheduled = "rescheduled", Staff = "staff",
        CandidateErased = "candidate_erased",
    }
    /// The state of the provider write that matches the event's state.
    CalendarSync {
        Pending = "pending", Sending = "sending", Synced = "synced", Failed = "failed",
    }
    CalendarSyncOperation {
        Create = "create", Delete = "delete", Purge = "purge",
    }
    CalendarSyncReason {
        NoCredential = "no_credential", AccessRevoked = "access_revoked",
        ProviderError = "provider_error", Conflict = "conflict", Unverified = "unverified",
    }
    ReminderChannel {
        Email = "email", Whatsapp = "whatsapp", Sms = "sms", None = "none",
    }
    ConfirmationChannel {
        Email = "email", Whatsapp = "whatsapp", Sms = "sms",
    }
    ConfirmationDelivery {
        Pending = "pending", Sending = "sending", Sent = "sent", Failed = "failed",
        Skipped = "skipped",
    }
    ReminderRecipient {
        Candidate = "candidate", Interviewer = "interviewer",
    }
    ReminderOffset {
        Day = "24h", Hour = "1h",
    }
    ReminderStatus {
        Pending = "pending", Sending = "sending", Sent = "sent", Skipped = "skipped",
        Failed = "failed",
    }
    ReminderOutcome {
        EventCancelled = "event_cancelled", TooLate = "too_late",
        CandidateErased = "candidate_erased", NoAddress = "no_address", NoChannel = "no_channel",
        SuppressedFallbackEmail = "suppressed_fallback_email",
        ChannelUnavailableFallbackEmail = "channel_unavailable_fallback_email",
        DestinationChangedFallbackEmail = "destination_changed_fallback_email",
        AccessRevoked = "access_revoked", SendFailed = "send_failed",
    }
}
