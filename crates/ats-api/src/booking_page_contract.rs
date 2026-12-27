//! The candidate booking page contract (interview scheduling spec §7.5), published for clients
//! before the handlers ship.

use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};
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

macro_rules! operation {
    ($name:ident, $method:ident, $path:literal, $id:literal, $description:literal,
     responses($($response:tt)*) $(, request_body = $body:ty)? $(, query($($query:tt)*))?) => {
        #[utoipa::path(
            $method, path = $path, tag = "scheduling", operation_id = $id,
            description = $description,
            params(
                ("Authorization" = String, Header, description = "`Scheduling <token>`, the link token."),
                $($($query)*)?
            ),
            $(request_body = $body,)?
            responses($($response)*
                (status = 401, description = "Invalid-token: one body for every refused link.", body = ProblemDetails, content_type = "application/problem+json"),
                (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
            ),
        )]
        #[allow(dead_code)] // OpenAPI declaration only.
        fn $name() {}
    };
}

operation!(
    get_state,
    get,
    "/v1/scheduling/current",
    "getSchedulingState",
    "Candidate booking page contract preview. Public: the link token is the only credential.",
    responses((
        status = 200,
        description = "The link's state.",
        body = SchedulingState,
        headers(("Cache-Control" = String, description = "no-store"))
    ),)
);

operation!(
    list_slots,
    get,
    "/v1/scheduling/current/slots",
    "listSchedulingSlots",
    "Candidate booking page contract preview. Public. A slot is in the window when from <= starts_at < to. The window is at most 336 elapsed hours (not 14 calendar days). The server cuts the window to the minimum notice and the horizon instead of refusing it, and a window with nothing left answers 200 with an empty list. At most 30 reads per link per minute.",
    responses(
        (
            status = 200,
            description = "The free slots.",
            body = SchedulingSlots,
            headers(("Cache-Control" = String, description = "no-store"))
        ),
        (
            status = 409,
            description = "Link-already-booked.",
            body = ProblemDetails,
            content_type = "application/problem+json"
        ),
        (
            status = 422,
            description = "Validation-failed: a missing or malformed from or to, to <= from, or more than 336 hours.",
            body = ProblemDetails,
            content_type = "application/problem+json"
        ),
        (
            status = 503,
            description = "Calendar-unavailable: retryable.",
            body = ProblemDetails,
            content_type = "application/problem+json"
        ),
    ),
    query(
        (
            "from" = String,
            Query,
            format = DateTime,
            description = "The first instant of the range."
        ),
        (
            "to" = String,
            Query,
            format = DateTime,
            description = "The end of the range, not included."
        ),
    )
);

operation!(
    book_slot,
    post,
    "/v1/scheduling/current/book",
    "bookSchedulingSlot",
    "Candidate booking page contract preview. Public. Requires Origin.",
    responses(
        (
            status = 200,
            description = "The state with the booking.",
            body = SchedulingState,
            headers(("Cache-Control" = String, description = "no-store"))
        ),
        (
            status = 403,
            description = "Csrf-rejected.",
            body = ProblemDetails,
            content_type = "application/problem+json"
        ),
        (
            status = 409,
            description = "Slot-unavailable, link-already-booked, or reminder-destination-changed (with the current state in `scheduling`). After link-already-booked, read the state.",
            body = SchedulingConflict,
            content_type = "application/problem+json"
        ),
        (
            status = 422,
            description = "Validation-failed.",
            body = ProblemDetails,
            content_type = "application/problem+json"
        ),
        (
            status = 503,
            description = "Calendar-unavailable: retryable.",
            body = ProblemDetails,
            content_type = "application/problem+json"
        ),
    ),
    request_body = BookSchedulingSlot
);

operation!(
    reschedule,
    post,
    "/v1/scheduling/current/reschedule",
    "rescheduleSchedulingBooking",
    "Candidate booking page contract preview. Public. Requires Origin. A retry with the same booking_id answers the current state.",
    responses(
        (
            status = 200,
            description = "The state, open again.",
            body = SchedulingState,
            headers(("Cache-Control" = String, description = "no-store"))
        ),
        (
            status = 403,
            description = "Csrf-rejected.",
            body = ProblemDetails,
            content_type = "application/problem+json"
        ),
        (
            status = 409,
            description = "Booking-changed (with the current state in `scheduling`) or scheduling-change-closed.",
            body = SchedulingConflict,
            content_type = "application/problem+json"
        ),
    ),
    request_body = ChangeSchedulingBooking
);

operation!(
    cancel,
    post,
    "/v1/scheduling/current/cancel",
    "cancelSchedulingBooking",
    "Candidate booking page contract preview. Public. Requires Origin. A cancel ends the link, so a retry answers 401.",
    responses(
        (
            status = 200,
            description = "The cancelled state.",
            body = SchedulingState,
            headers(("Cache-Control" = String, description = "no-store"))
        ),
        (
            status = 403,
            description = "Csrf-rejected.",
            body = ProblemDetails,
            content_type = "application/problem+json"
        ),
        (
            status = 409,
            description = "Booking-changed (with the current state in `scheduling`) or scheduling-change-closed.",
            body = SchedulingConflict,
            content_type = "application/problem+json"
        ),
    ),
    request_body = ChangeSchedulingBooking
);

operation!(
    get_calendar_file,
    get,
    "/v1/scheduling/current/calendar.ics",
    "getSchedulingCalendarFile",
    "Candidate booking page contract preview. Public. The interview as an RFC 5545 file, without the link or its token.",
    responses(
        (
            status = 200,
            description = "The calendar file.",
            body = String,
            content_type = "text/calendar",
            headers(
                ("Cache-Control" = String, description = "no-store"),
                ("Content-Disposition" = String, description = "attachment"),
            )
        ),
        (
            status = 404,
            description = "Not-found: no confirmed booking.",
            body = ProblemDetails,
            content_type = "application/problem+json"
        ),
    )
);

#[derive(OpenApi)]
#[openapi(paths(
    get_state,
    list_slots,
    book_slot,
    reschedule,
    cancel,
    get_calendar_file,
))]
struct SchedulingContract;

/// Adds the unserved operations, marked `x-contract-only`.
pub(crate) fn add_to(document: &mut utoipa::openapi::OpenApi) {
    let mut preview = SchedulingContract::openapi();
    for path in preview.paths.paths.values_mut() {
        for operation in [&mut path.get, &mut path.post].into_iter().flatten() {
            operation.extensions = Some(
                [("x-contract-only", serde_json::Value::Bool(true))]
                    .into_iter()
                    .collect(),
            );
        }
    }
    document.merge(preview);
}
