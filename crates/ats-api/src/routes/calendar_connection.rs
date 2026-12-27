//! The user's own calendar connection (spec §7.3, ADR 0023 A2). A user session only.

use ats_core::auth::api_keys::Guard;
use ats_core::scheduling::calendar::ProviderKind;
use ats_core::scheduling::connections::{self, ConnectError, REQUEST_LIFETIME};
use axum::Json;
use axum::extract::State;
use axum::http::HeaderValue;
use axum::http::header::{CACHE_CONTROL, SET_COOKIE};
use axum::response::{IntoResponse, Response};

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::routes::team::database_error;
use crate::scheduling_contract::{
    AuthorizeCalendarConnection, CalendarAuthorization, CalendarProviderName,
};

/// The cookie that binds one authorization request to the browser that started it.
pub const CONNECT_COOKIE: &str = "__Host-veytor_calendar_oauth";

const CALLBACK_PATH: &str = "/v1/calendar/oauth/callback";

/// Start a connect, or a reconnect of a connection that needs one.
///
/// Send the browser to `authorization_url`. A user session only.
#[utoipa::path(
    post, path = "/v1/me/calendar-connection/authorize", tag = "scheduling",
    operation_id = "authorizeCalendarConnection",
    request_body = AuthorizeCalendarConnection,
    responses(
        (status = 200, description = "Send the browser to `authorization_url`.", body = CalendarAuthorization, headers(("Set-Cookie" = String, description = "The single-use state cookie, 10 minutes."))),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller is an API key; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Calendar-already-connected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: the provider is not configured, or the body is malformed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Encryption-not-configured, or a database lock wait timed out.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn authorize_calendar_connection(
    State(state): State<AppState>,
    ctx: AuthContext,
    ApiJson(input): ApiJson<AuthorizeCalendarConnection>,
) -> Result<Response, ApiError> {
    ctx.require_user_session()?;
    let session = ctx.session().ok_or(ApiError::Forbidden)?;
    let kind = match input.provider {
        CalendarProviderName::Google => ProviderKind::Google,
        CalendarProviderName::Microsoft => ProviderKind::Microsoft,
    };
    let provider = state.calendars.get(kind).ok_or_else(|| {
        ApiError::Validation(vec![FieldError::with_code(
            "/provider",
            "provider.not_configured",
            "This provider is not set up on this server.",
        )])
    })?;
    let keys = state
        .secrets
        .as_deref()
        .ok_or(ApiError::EncryptionNotConfigured)?;
    let origin = state.auth.public_origin.as_deref().ok_or_else(|| {
        ApiError::internal(ats_core::config::ConfigError::Missing {
            name: "PUBLIC_ORIGIN",
        })
    })?;
    let authorization = connections::authorize(
        &state.pool,
        session,
        provider.as_ref(),
        keys,
        format!("{origin}{CALLBACK_PATH}"),
        Guard {
            clock: state.clock.as_ref(),
            lock_timeout: state.lock_timeout,
        },
    )
    .await
    .map_err(|error| match error {
        ConnectError::Unauthenticated => ApiError::Unauthenticated,
        ConnectError::AlreadyConnected => ApiError::CalendarAlreadyConnected,
        ConnectError::Encrypt(error) => ApiError::internal(error),
        ConnectError::Db(error) => database_error(error, state.lock_timeout),
    })?;

    let cookie = format!(
        "{CONNECT_COOKIE}={}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age={}",
        authorization.cookie.expose(),
        REQUEST_LIFETIME.as_secs()
    );
    let mut response = Json(CalendarAuthorization {
        authorization_url: authorization.url.into(),
    })
    .into_response();
    let headers = response.headers_mut();
    headers.insert(
        SET_COOKIE,
        HeaderValue::from_str(&cookie).expect("the cookie is base64url and fixed ASCII"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}
