//! Calendar connections (spec §7.3, ADR 0023 A2). The `/v1/me` operations take a user session
//! only.

use ats_core::auth::api_keys::Guard;
use ats_core::auth::permissions::OrgPermission;
use ats_core::ids::UserId;
use ats_core::privacy::audit::{Actor, CalendarDisconnectedBy, TraceId};
use ats_core::repo;
use ats_core::scheduling::calendar::{ProviderKind, ReconnectReason};
use ats_core::scheduling::connections::{
    self, CallbackResult, ConnectError, Context, REQUEST_LIFETIME, Redirect,
};
use ats_core::secret::Secret;
use ats_core::secrets::SecretKeys;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, COOKIE, LOCATION, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;

use crate::app::AppState;
use crate::auth::{AuthContext, optional_session};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::team::{database_error, path_id};
use crate::scheduling_contract::{
    AuthorizeCalendarConnection, CalendarAuthorization, CalendarConnection,
    CalendarConnectionStatus, CalendarProviderName, CalendarReconnectReason, MyCalendarConnection,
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

fn provider_name(kind: ProviderKind) -> Result<CalendarProviderName, ApiError> {
    match kind {
        ProviderKind::Google => Ok(CalendarProviderName::Google),
        ProviderKind::Microsoft => Ok(CalendarProviderName::Microsoft),
        // The provider of test builds has no name in the API.
        #[allow(unreachable_patterns)]
        _ => Err(ApiError::internal(std::io::Error::other(
            "a calendar provider the API does not offer",
        ))),
    }
}

fn keys(state: &AppState) -> Result<&SecretKeys, ApiError> {
    state
        .secrets
        .as_deref()
        .ok_or(ApiError::EncryptionNotConfigured)
}

fn context<'a>(
    state: &'a AppState,
    keys: &'a SecretKeys,
    trace: Option<&'a TraceId>,
) -> Context<'a> {
    Context {
        pool: &state.pool,
        providers: &state.calendars,
        keys,
        guard: Guard {
            clock: state.clock.as_ref(),
            lock_timeout: state.lock_timeout,
        },
        trace_id: trace,
    }
}

fn connect_error(error: ConnectError, state: &AppState) -> ApiError {
    match error {
        ConnectError::Unauthenticated => ApiError::Unauthenticated,
        ConnectError::AlreadyConnected => ApiError::CalendarAlreadyConnected,
        ConnectError::Encrypt(error) => ApiError::internal(error),
        ConnectError::Db(error) => database_error(error, state.lock_timeout),
    }
}

/// Your calendar connection, or `null`, and the providers you can connect.
#[utoipa::path(
    get, path = "/v1/me/calendar-connection", tag = "scheduling",
    operation_id = "getMyCalendarConnection",
    responses(
        (status = 200, description = "The connection, or null.", body = MyCalendarConnection),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller is an API key.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_my_calendar_connection(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<MyCalendarConnection>, ApiError> {
    ctx.require_user_session()?;
    let user = ctx.user_id().ok_or(ApiError::Forbidden)?;
    let mut tx = ctx.tenant_tx().await?;
    let stored = repo::calendar_connections::get(&mut tx, user).await?;
    tx.commit().await?;
    let connection = match stored {
        None => None,
        Some(row) => Some(CalendarConnection {
            id: row.id.as_uuid(),
            provider: provider_name(row.provider)?,
            account_email: row.account_email,
            status: match row.needs_reconnect {
                None => CalendarConnectionStatus::Active,
                Some(_) => CalendarConnectionStatus::NeedsReconnect,
            },
            status_reason: row.needs_reconnect.map(|reason| match reason {
                ReconnectReason::TokenRevoked => CalendarReconnectReason::TokenRevoked,
                ReconnectReason::ScopeMissing => CalendarReconnectReason::ScopeMissing,
            }),
            created_at: row.created_at.to_string(),
        }),
    };
    Ok(Json(MyCalendarConnection {
        connection,
        available_providers: state
            .calendars
            .kinds()
            .map(provider_name)
            .collect::<Result<_, _>>()?,
    }))
}

/// The query of the provider's redirect. No `Debug`: the code is a secret.
#[derive(Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

fn connect_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == CONNECT_COOKIE)
        .map(|(_, value)| value.to_owned())
}

/// Where the provider sends the browser back. Every answer clears the state cookie.
#[utoipa::path(
    get, path = "/v1/calendar/oauth/callback", tag = "scheduling",
    operation_id = "completeCalendarAuthorization",
    params(
        ("code" = Option<String>, Query, description = "The authorization code, when the user agreed."),
        ("state" = Option<String>, Query, description = "The request's state."),
        ("error" = Option<String>, Query, description = "The provider's error, instead of `code`."),
    ),
    responses(
        (status = 303, description = "To `/settings/calendar?result=<result>`: `connected`, `denied`, `expired`, `invalid_state`, `scope_missing`, `exchange_failed`, or `already_connected`. Only `connected` stores anything.", headers(("Location" = String, description = "The settings page."), ("Set-Cookie" = String, description = "Clears the state cookie."))),
    ),
)]
pub async fn complete_calendar_authorization(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    headers: HeaderMap,
    query: Result<Query<CallbackQuery>, QueryRejection>,
) -> Response {
    let mut response = callback(&state, &request_id, &headers, query)
        .await
        .map(|result| {
            (
                StatusCode::SEE_OTHER,
                [(
                    LOCATION,
                    format!("/settings/calendar?result={}", result.as_str()),
                )],
            )
                .into_response()
        })
        .unwrap_or_else(IntoResponse::into_response);
    let headers = response.headers_mut();
    headers.insert(
        SET_COOKIE,
        HeaderValue::from_static(
            "__Host-veytor_calendar_oauth=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0",
        ),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn callback(
    state: &AppState,
    request_id: &Option<Extension<RequestId>>,
    headers: &HeaderMap,
    query: Result<Query<CallbackQuery>, QueryRejection>,
) -> Result<CallbackResult, ApiError> {
    let Ok(Query(query)) = query else {
        return Ok(CallbackResult::InvalidState);
    };
    // Without a live session there is nobody to connect.
    let session = optional_session(headers, state).await?;
    let Some(session) = session.as_ref().and_then(AuthContext::session) else {
        return Ok(CallbackResult::Expired);
    };
    let keys = keys(state)?;
    let trace = TraceId::parse(trace_id(request_id));
    let origin = public_origin(state)?;
    connections::complete(
        context(state, keys, trace.as_ref()),
        session,
        Redirect {
            cookie: connect_cookie(headers),
            state: query.state,
            code: query.code.map(Secret::new),
            refused: query.error.is_some(),
        },
        format!("{origin}{CALLBACK_PATH}"),
    )
    .await
    .map_err(|error| connect_error(error, state))
}

fn public_origin(state: &AppState) -> Result<&str, ApiError> {
    state.auth.public_origin.as_deref().ok_or_else(|| {
        ApiError::internal(ats_core::config::ConfigError::Missing {
            name: "PUBLIC_ORIGIN",
        })
    })
}

/// Disconnect your calendar. A user session only.
#[utoipa::path(
    delete, path = "/v1/me/calendar-connection", tag = "scheduling",
    operation_id = "disconnectMyCalendar",
    responses(
        (status = 204, description = "Disconnected, now or before."),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller is an API key; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Encryption-not-configured, or a database lock wait timed out.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn disconnect_my_calendar(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
) -> Result<StatusCode, ApiError> {
    ctx.require_user_session()?;
    let session = ctx.session().ok_or(ApiError::Forbidden)?;
    let user = ctx.user_id().ok_or(ApiError::Forbidden)?;
    let keys = keys(&state)?;
    let trace = TraceId::parse(trace_id(&request_id));
    connections::disconnect(
        context(&state, keys, trace.as_ref()),
        session.scope(),
        user,
        Actor::User(user),
        CalendarDisconnectedBy::User,
    )
    .await
    .map_err(|error| connect_error(error, &state))?;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove another user's calendar connection. Needs `users.manage`.
#[utoipa::path(
    delete, path = "/v1/users/{user_id}/calendar-connection", tag = "scheduling",
    operation_id = "disconnectUserCalendar",
    params(("user_id" = String, Path, format = "uuid", description = "The user's ID.")),
    responses(
        (status = 204, description = "Disconnected, now or before."),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `users.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such user in your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Encryption-not-configured, or a database lock wait timed out.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn disconnect_user_calendar(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    Path(user_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    ctx.require(OrgPermission::UsersManage)?;
    let user = UserId::from_uuid(path_id(&user_id)?);
    let mut tx = ctx.tenant_tx().await?;
    let found = repo::users::get(&mut tx, user).await?;
    tx.commit().await?;
    found.ok_or(ApiError::NotFound)?;
    let keys = keys(&state)?;
    let trace = TraceId::parse(trace_id(&request_id));
    let actor = ctx.actor();
    connections::disconnect(
        context(&state, keys, trace.as_ref()),
        ctx.tenant_scope(),
        user,
        actor,
        CalendarDisconnectedBy::Admin,
    )
    .await
    .map_err(|error| connect_error(error, &state))?;
    Ok(StatusCode::NO_CONTENT)
}
