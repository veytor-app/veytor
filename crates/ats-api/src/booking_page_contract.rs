//! The bodies of the candidate booking page operations (interview scheduling spec §7.5).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::ProblemDetails;

/// The status of a link. `cancelled` appears only in the answer to the page's own cancel: every
/// later request on that link, and every other link state, answers `401`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SchedulingStateStatus {
    Open,
    Booked,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SchedulingReminderChannel {
    Email,
    Whatsapp,
    Sms,
    None,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SchedulingInterview {
    /// Null once the candidate's data is erased.
    #[schema(required = true)]
    pub title: Option<String>,
    pub duration_minutes: u32,
}

/// A reminder channel the candidate may choose. The last three members are null for `email` and
/// `none`.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SchedulingReminderOption {
    pub channel: SchedulingReminderChannel,
    /// The candidate's number, masked to its last two digits.
    #[schema(required = true)]
    pub destination_hint: Option<String>,
    /// Opaque. Sent back with the booking.
    #[schema(required = true)]
    pub reminder_offer: Option<String>,
    /// The consent sentence in the state's locale, shown as received.
    #[schema(required = true)]
    pub consent_text: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SchedulingBooking {
    /// The revision of the booking: a reschedule or a cancel names it.
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(format = DateTime)]
    pub starts_at: String,
    #[schema(format = DateTime)]
    pub ends_at: String,
    pub interviewer_display_name: String,
    /// The IANA time zone the candidate chose.
    pub time_zone: String,
    /// Null until the calendar event holds a meeting link.
    #[schema(required = true)]
    pub video_url: Option<String>,
    pub reminder_channel: SchedulingReminderChannel,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SchedulingNotice {
    pub privacy_portal_url: String,
}

/// What the candidate's booking page reads.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SchedulingState {
    pub organization_name: String,
    pub job_title: String,
    /// The language of the page.
    pub locale: String,
    pub status: SchedulingStateStatus,
    pub interview: SchedulingInterview,
    /// The server's time at the answer plus the link's horizon, so it moves with each answer.
    #[schema(format = DateTime)]
    pub horizon_end: String,
    pub reminder_channels: Vec<SchedulingReminderOption>,
    #[schema(required = true)]
    pub booking: Option<SchedulingBooking>,
    pub reschedules_left: u32,
    pub notice: SchedulingNotice,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SchedulingSlot {
    #[schema(format = DateTime)]
    pub starts_at: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct SchedulingSlots {
    pub duration_minutes: u32,
    pub slots: Vec<SchedulingSlot>,
    #[schema(format = DateTime)]
    pub server_now: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BookSchedulingSlot {
    #[schema(format = DateTime)]
    pub starts_at: String,
    /// An IANA time zone name.
    pub time_zone: String,
    pub reminder_channel: SchedulingReminderChannel,
    /// As received with the channel. Required for `whatsapp` and `sms`: a missing one is `422`
    /// and one that no longer matches is `409 reminder-destination-changed`. For `email` and
    /// `none`, a value other than `null` is `422`.
    #[serde(default)]
    pub reminder_offer: Option<String>,
}

/// The body of a reschedule and of a cancel.
#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangeSchedulingBooking {
    #[schema(value_type = String, format = "uuid")]
    pub booking_id: Uuid,
}

/// The `409` of a booking, a reschedule and a cancel.
#[derive(Serialize, ToSchema)]
pub struct SchedulingConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// The current state. Always present on `booking-changed` and
    /// `reminder-destination-changed`, and absent, not `null`, on every other `409`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub scheduling: Option<SchedulingState>,
}

/// The state holds a title, a name and a meeting link, so it never reaches a log.
impl std::fmt::Debug for SchedulingState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SchedulingState").finish_non_exhaustive()
    }
}
