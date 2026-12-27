//! The bodies of the calendar connection operations (interview scheduling spec §7.3).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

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
