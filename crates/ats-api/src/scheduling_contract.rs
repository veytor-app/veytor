//! Calendar connection contracts (interview scheduling spec §7.3, ADR 0023 A2), published for
//! clients before the handlers ship. No operation here is served.

use serde::{Deserialize, Serialize};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;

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

#[derive(OpenApi)]
#[openapi(paths(
    get_my_calendar_connection,
    authorize_calendar_connection,
    complete_calendar_authorization,
    disconnect_my_calendar,
    disconnect_user_calendar,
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
