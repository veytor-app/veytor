//! Interview scheduling contracts, published for clients before the handlers ship: the calendar
//! connection (spec §7.3, ADR 0023 A2) and the staff operations on scheduling links (§7.4) and
//! interviews (§7.6). No operation here is served.

use ats_core::scheduling::booking::{
    CalendarSync, CalendarSyncReason, ConfirmationChannel, ConfirmationDelivery, InvitationChannel,
    InvitationDelivery, ReminderChannel, ReminderOffset, ReminderOutcome, ReminderRecipient,
    ReminderStatus, ScheduledEventCancelReason, ScheduledEventStatus, SchedulingLinkStatus,
};
use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;
use crate::routes::jobs::{CreatedByBody, FindingBody};
use crate::routes::scheduling::InterviewerEligibility;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CalendarProviderName {
    Google,
    Microsoft,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CalendarConnectionStatus {
    Active,
    NeedsReconnect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CalendarReconnectReason {
    TokenRevoked,
    ScopeMissing,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CalendarConnection {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub provider: CalendarProviderName,
    /// A label only. Null when the provider gives no address.
    #[schema(required = true)]
    pub account_email: Option<String>,
    pub status: CalendarConnectionStatus,
    /// Set exactly when `status` is `needs_reconnect`.
    #[schema(required = true)]
    pub status_reason: Option<CalendarReconnectReason>,
    #[schema(format = DateTime)]
    pub created_at: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct MyCalendarConnection {
    #[schema(required = true)]
    pub connection: Option<CalendarConnection>,
    /// The providers this deployment has a client for.
    pub available_providers: Vec<CalendarProviderName>,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthorizeCalendarConnection {
    pub provider: CalendarProviderName,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CalendarAuthorization {
    /// Where the browser goes to grant access.
    #[schema(format = "uri")]
    pub authorization_url: String,
}

/// An interviewer pool or an interviewer, as a link or an interview names them.
#[derive(Serialize, ToSchema)]
pub struct SchedulingPoolName {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub struct SchedulingInterviewer {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub display_name: String,
}

#[derive(Serialize, ToSchema)]
pub struct SchedulingInterviewerEligibility {
    pub user: SchedulingInterviewer,
    pub eligibility: InterviewerEligibility,
}

#[derive(Serialize, ToSchema)]
pub struct SchedulingLinkCreateConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// With `calendar-not-connected`: every interviewer the link names, with the reason. Absent
    /// with `application-held`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interviewers: Option<Vec<SchedulingInterviewerEligibility>>,
}

#[derive(Serialize, ToSchema)]
pub struct SchedulingLinkCreateRefusal<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// Present only with the code `scheduling.link_exists`: the application's link.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub existing_link_id: Option<Uuid>,
}

/// Names exactly one of `pool_id` and `interviewer_user_id`.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSchedulingLink {
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub pool_id: Option<Uuid>,
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub interviewer_user_id: Option<Uuid>,
    /// Shown to the candidate and used as the event's title.
    #[schema(min_length = 1, max_length = 120)]
    pub title: String,
    /// A multiple of 15.
    #[schema(minimum = 15, maximum = 240)]
    pub duration_minutes: u16,
    #[serde(default)]
    #[schema(minimum = 0, maximum = 10080, default = 720)]
    pub min_notice_minutes: Option<u32>,
    #[serde(default)]
    #[schema(minimum = 1, maximum = 60, default = 14)]
    pub horizon_days: Option<u16>,
    #[serde(default)]
    #[schema(minimum = 1, maximum = 30, default = 7)]
    pub expires_in_days: Option<u16>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResendSchedulingLink {
    #[serde(default)]
    #[schema(minimum = 1, maximum = 30)]
    pub expires_in_days: Option<u16>,
}

/// A scheduling link. It never carries the token or the booking URL.
#[derive(Serialize, ToSchema)]
pub struct SchedulingLink {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub stage_id: Uuid,
    #[schema(required = true)]
    pub pool: Option<SchedulingPoolName>,
    #[schema(required = true)]
    pub interviewer: Option<SchedulingInterviewer>,
    /// Null only after the candidate's erasure.
    #[schema(required = true)]
    pub title: Option<String>,
    /// The guardrail's warnings on the title; only the answer to a create has any.
    pub title_findings: Vec<FindingBody>,
    pub duration_minutes: u16,
    pub min_notice_minutes: u32,
    pub horizon_days: u16,
    pub status: SchedulingLinkStatus,
    #[schema(format = DateTime)]
    pub expires_at: String,
    pub link_version: u32,
    pub reschedule_count: u16,
    pub invitation_channel: InvitationChannel,
    pub invitation_delivery: InvitationDelivery,
    #[schema(required = true, format = DateTime)]
    pub shared_at: Option<String>,
    pub created_by: CreatedByBody,
    #[schema(format = DateTime)]
    pub created_at: String,
    pub events: Vec<ScheduledInterview>,
}

#[derive(Serialize, ToSchema)]
pub struct SchedulingLinkList {
    pub items: Vec<SchedulingLink>,
}

/// The one answer that holds a booking credential.
#[derive(Serialize, ToSchema)]
pub struct SharedSchedulingLink {
    pub link: SchedulingLink,
    /// The booking link. Anyone who holds it can book, reschedule, and cancel.
    #[schema(format = "uri")]
    pub url: String,
}

#[derive(Serialize, ToSchema)]
pub struct InterviewCandidate {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    /// Masked as the caller's permissions say. Null after erasure.
    #[schema(required = true)]
    pub full_name: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct InterviewJob {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub title: String,
}

#[derive(Serialize, ToSchema)]
pub struct InterviewReminder {
    pub recipient: ReminderRecipient,
    pub offset_kind: ReminderOffset,
    pub channel: ReminderChannel,
    pub status: ReminderStatus,
    #[schema(required = true)]
    pub outcome_code: Option<ReminderOutcome>,
}

#[derive(Serialize, ToSchema)]
pub struct ScheduledInterview {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub link_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    pub candidate: InterviewCandidate,
    pub job: InterviewJob,
    #[schema(required = true)]
    pub title: Option<String>,
    #[schema(format = DateTime)]
    pub starts_at: String,
    #[schema(format = DateTime)]
    pub ends_at: String,
    pub interviewer: SchedulingInterviewer,
    #[schema(required = true)]
    pub pool: Option<SchedulingPoolName>,
    pub status: ScheduledEventStatus,
    #[schema(required = true)]
    pub cancel_reason: Option<ScheduledEventCancelReason>,
    pub calendar_sync: CalendarSync,
    #[schema(required = true)]
    pub calendar_sync_reason: Option<CalendarSyncReason>,
    #[schema(required = true, format = "uri")]
    pub video_url: Option<String>,
    /// Null after erasure.
    #[schema(required = true)]
    pub candidate_time_zone: Option<String>,
    pub reminder_channel: ReminderChannel,
    #[schema(required = true)]
    pub confirmation_channel: Option<ConfirmationChannel>,
    pub confirmation_delivery: ConfirmationDelivery,
    /// False only for a staff cancel that no channel could carry.
    pub candidate_notified: bool,
    pub reminders: Vec<InterviewReminder>,
    #[schema(format = DateTime)]
    pub booked_at: String,
    #[schema(required = true, format = DateTime)]
    pub cancelled_at: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ScheduledInterviewList {
    pub items: Vec<ScheduledInterview>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CancelInterview {
    /// Whether the candidate may book again with the same link.
    pub reopen_link: bool,
}

#[utoipa::path(
    get, path = "/v1/me/calendar-connection", tag = "scheduling",
    operation_id = "getMyCalendarConnection",
    description = "Calendar connection contract preview. Your own connection; a user session only.",
    responses(
        (status = 200, description = "The connection, or null.", body = MyCalendarConnection),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller is an API key.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn get_my_calendar_connection() {}

#[utoipa::path(
    post, path = "/v1/me/calendar-connection/authorize", tag = "scheduling",
    operation_id = "authorizeCalendarConnection",
    description = "Calendar connection contract preview. Starts a connect or a reconnect; a user session only. Sets the `__Host-veytor_calendar_oauth` cookie that the callback needs.",
    request_body = AuthorizeCalendarConnection,
    responses(
        (status = 200, description = "Send the browser to `authorization_url`.", body = CalendarAuthorization, headers(("Set-Cookie" = String, description = "The single-use state cookie, 10 minutes."))),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller is an API key; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Calendar-already-connected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: the provider is not configured, or the body is malformed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Encryption-not-configured.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn authorize_calendar_connection() {}

#[utoipa::path(
    get, path = "/v1/calendar/oauth/callback", tag = "scheduling",
    operation_id = "completeCalendarAuthorization",
    description = "Calendar connection contract preview. The provider's redirect, a top-level browser navigation with the session cookie and the state cookie. Every answer clears the state cookie.",
    params(
        ("code" = Option<String>, Query, description = "The authorization code, when the user agreed."),
        ("state" = Option<String>, Query, description = "The request's state."),
        ("error" = Option<String>, Query, description = "The provider's error, instead of `code`."),
    ),
    responses(
        (status = 303, description = "To `/settings/calendar?result=<result>`: `connected`, `denied`, `expired`, `invalid_state`, `scope_missing`, `exchange_failed`, or `already_connected`. Only `connected` stores anything.", headers(("Location" = String, description = "The settings page."), ("Set-Cookie" = String, description = "Clears the state cookie."))),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn complete_calendar_authorization() {}

#[utoipa::path(
    delete, path = "/v1/me/calendar-connection", tag = "scheduling",
    operation_id = "disconnectMyCalendar",
    description = "Calendar connection contract preview. A user session only.",
    responses(
        (status = 204, description = "Disconnected, now or before."),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller is an API key; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn disconnect_my_calendar() {}

#[utoipa::path(
    delete, path = "/v1/users/{user_id}/calendar-connection", tag = "scheduling",
    operation_id = "disconnectUserCalendar",
    description = "Calendar connection contract preview. Removes another user's connection. Needs `users.manage`.",
    params(("user_id" = String, Path, format = "uuid", description = "The user's ID.")),
    responses(
        (status = 204, description = "Disconnected, now or before."),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `users.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such user in your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn disconnect_user_calendar() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/scheduling-links", tag = "scheduling",
    operation_id = "createSchedulingLink",
    description = "Scheduling contract preview. Needs `scheduling.manage`. A candidate without an email or a phone is never a reason to refuse.",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("application_id" = String, Path, format = "uuid", description = "The application's ID."),
    ),
    request_body = CreateSchedulingLink,
    responses(
        (status = 201, description = "The link.", body = SchedulingLink),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Calendar-not-connected (no eligible interviewer, with the reason per user in `interviewers`) or application-held.", body = SchedulingLinkCreateConflict, content_type = "application/problem+json"),
        (status = 410, description = "Candidate-anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: the body, `scheduling.link_exists` (at the pointer `\"\"`, with `existing_link_id`), an archived pool, an interviewer without `interviews.feedback.write` in the unit, or a guardrail finding at `/title`.", body = SchedulingLinkCreateRefusal, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn create_scheduling_link() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/scheduling-links", tag = "scheduling",
    operation_id = "listSchedulingLinks",
    description = "Scheduling contract preview. Needs `scheduling.read`.",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("application_id" = String, Path, format = "uuid", description = "The application's ID."),
    ),
    responses(
        (status = 200, description = "The application's links with their interviews.", body = SchedulingLinkList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.read`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn list_scheduling_links() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/resend", tag = "scheduling",
    operation_id = "resendSchedulingLink",
    description = "Scheduling contract preview. Needs `scheduling.manage`. Ends every older link and sends a new one.",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("link_id" = String, Path, format = "uuid", description = "The scheduling link's ID."),
    ),
    request_body = ResendSchedulingLink,
    responses(
        (status = 200, description = "The link.", body = SchedulingLink),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: a cancelled, expired, or completed link cannot be resent.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate-anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn resend_scheduling_link() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/share", tag = "scheduling",
    operation_id = "shareSchedulingLink",
    description = "Scheduling contract preview. Needs `scheduling.manage`. Ends every older link and answers the new booking URL, once.",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("link_id" = String, Path, format = "uuid", description = "The scheduling link's ID."),
    ),
    responses(
        (status = 200, description = "The link and its URL. Never stored.", body = SharedSchedulingLink, headers(("Cache-Control" = String, description = "`no-store`."))),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: a cancelled, expired, or completed link cannot be shared.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "Candidate-anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn share_scheduling_link() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/scheduling-links/{link_id}/cancel", tag = "scheduling",
    operation_id = "cancelSchedulingLink",
    description = "Scheduling contract preview. Needs `scheduling.manage`. Also cancels the confirmed interview of the link.",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("link_id" = String, Path, format = "uuid", description = "The scheduling link's ID."),
    ),
    responses(
        (status = 200, description = "The link.", body = SchedulingLink),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Scheduling-change-closed: the link is not `open` or `booked`, or its interview has started.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn cancel_scheduling_link() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/interviews", tag = "scheduling",
    operation_id = "listApplicationInterviews",
    description = "Scheduling contract preview. Needs `scheduling.read`.",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("application_id" = String, Path, format = "uuid", description = "The application's ID."),
    ),
    responses(
        (status = 200, description = "Newest first.", body = ScheduledInterviewList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.read`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn list_application_interviews() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/interviews/{event_id}/cancel", tag = "scheduling",
    operation_id = "cancelInterview",
    description = "Scheduling contract preview. Needs `scheduling.manage`.",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("event_id" = String, Path, format = "uuid", description = "The interview's ID."),
    ),
    request_body = CancelInterview,
    responses(
        (status = 200, description = "The interview.", body = ScheduledInterview),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `scheduling.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: not in this business unit of your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Scheduling-change-closed: already cancelled or started.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn cancel_interview() {}

#[utoipa::path(
    get, path = "/v1/me/interviews", tag = "scheduling",
    operation_id = "listMyInterviews",
    description = "Scheduling contract preview. Your own confirmed interviews, each only while you have access to its business unit and hold `interviews.feedback.write` there. A user session only.",
    params(
        ("from" = Option<String>, Query, format = DateTime, description = "Only interviews that start at or after this instant."),
        ("to" = Option<String>, Query, format = DateTime, description = "Only interviews that start before this instant."),
    ),
    responses(
        (status = 200, description = "The interviews.", body = ScheduledInterviewList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller is an API key.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: a bad instant.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration only.
fn list_my_interviews() {}

#[derive(OpenApi)]
#[openapi(paths(
    get_my_calendar_connection,
    authorize_calendar_connection,
    complete_calendar_authorization,
    disconnect_my_calendar,
    disconnect_user_calendar,
    create_scheduling_link,
    list_scheduling_links,
    resend_scheduling_link,
    share_scheduling_link,
    cancel_scheduling_link,
    list_application_interviews,
    cancel_interview,
    list_my_interviews,
))]
struct SchedulingContract;

/// Adds the unserved operations, marked `x-contract-only`, and their schemas.
pub(crate) fn add_to(document: &mut utoipa::openapi::OpenApi) {
    let mut preview = SchedulingContract::openapi();
    for path in preview.paths.paths.values_mut() {
        for operation in [&mut path.get, &mut path.post, &mut path.delete]
            .into_iter()
            .flatten()
        {
            operation.extensions = Some(
                [("x-contract-only", serde_json::Value::Bool(true))]
                    .into_iter()
                    .collect(),
            );
        }
    }
    document.merge(preview);
}
