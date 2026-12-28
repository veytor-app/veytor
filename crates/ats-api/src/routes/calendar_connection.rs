//! Calendar connections (spec §7.3, ADR 0023 A2). The `/v1/me` operations take a user session
//! only.

use ats_core::auth::api_keys::Guard;
use ats_core::ids::UserId;
use ats_core::privacy::audit::{CalendarDisconnectedBy, TraceId};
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
use crate::auth::{AuthContext, DeferredSession, optional_session};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::team::{credential_accepted, database_error, end_guarded, path_id};
use crate::routes::users::{audit_actor, begin_user_write, permit_target, require_users_manage};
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
    .map_err(|error| connect_error(error, &state))?;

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

fn provider_name(kind: ProviderKind) -> CalendarProviderName {
    match kind {
        ProviderKind::Google => CalendarProviderName::Google,
        ProviderKind::Microsoft => CalendarProviderName::Microsoft,
    }
}

pub(crate) fn context<'a>(
    state: &'a AppState,
    keys: Option<&'a SecretKeys>,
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
        ConnectError::NoKeys => ApiError::EncryptionNotConfigured,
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
            provider: provider_name(row.provider),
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
        available_providers: state.calendars.kinds().map(provider_name).collect(),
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
    // This answer is a page in the user's browser, so a failure redirects like every other
    // result. The query is not logged: it holds the code.
    let result = callback(&state, &request_id, &headers, query)
        .await
        .unwrap_or_else(|error| {
            tracing::error!(
                trace_id = trace_id(&request_id),
                error = ?crate::safe_cause::of(&error),
                "the calendar callback failed"
            );
            CallbackResult::ExchangeFailed
        });
    let location = format!("/settings/calendar?result={}", result.as_str());
    let mut response = (StatusCode::SEE_OTHER, [(LOCATION, location)]).into_response();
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
    let trace = TraceId::parse(trace_id(request_id));
    let origin = public_origin(state)?;
    connections::complete(
        context(state, state.secrets.as_deref(), trace.as_ref()),
        session,
        Redirect {
            cookie: connect_cookie(headers),
            state: query.state,
            code: query.code.map(Secret::new),
            error: query.error,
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
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn disconnect_my_calendar(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
) -> Result<StatusCode, ApiError> {
    ctx.require_user_session()?;
    let session = ctx.session().ok_or(ApiError::Forbidden)?;
    let trace = TraceId::parse(trace_id(&request_id));
    connections::disconnect_own(
        context(&state, state.secrets.as_deref(), trace.as_ref()),
        session,
    )
    .await
    .map_err(|error| connect_error(error, &state))?;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove another user's calendar connection. Needs `users.manage`, and `owners.manage` for an
/// owner.
///
/// Only a user session removes the connection of an `owner` or an `admin`: an API key acts on `member` users only (spec §6.2).
#[utoipa::path(
    delete, path = "/v1/users/{user_id}/calendar-connection", tag = "scheduling",
    operation_id = "disconnectUserCalendar",
    params(("user_id" = String, Path, format = "uuid", description = "The user's ID.")),
    responses(
        (status = 204, description = "Disconnected, now or before."),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner; an API key on an owner or an admin; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such user in your organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn disconnect_user_calendar(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    caller: DeferredSession,
    Path(user_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let result = remove_for(&state, &caller.0, &user_id, trace_id(&request_id)).await;
    if credential_accepted(&result) {
        caller.record_accepted(&state).await;
    }
    result
}

/// A user write (multi-tenant spec §7.5): the target's role is read under the organization lock, in the
/// transaction that removes the connection.
async fn remove_for(
    state: &AppState,
    ctx: &AuthContext,
    raw_id: &str,
    trace_id: &str,
) -> Result<StatusCode, ApiError> {
    let id = UserId::from_uuid(path_id(raw_id)?);
    require_users_manage(ctx)?;
    let trace = TraceId::parse(trace_id);
    let context = context(state, state.secrets.as_deref(), trace.as_ref());
    // The user keeps every role, so no authorization lock (ADR 0014 A1).
    let (mut tx, standing) = begin_user_write(state, ctx, None).await?;
    let outcome = async {
        let user = repo::users::get(&mut tx, id)
            .await?
            .ok_or(ApiError::NotFound)?;
        permit_target(&standing, user.org_role)?;
        connections::remove(
            &mut tx,
            context,
            user.id,
            audit_actor(standing.actor),
            CalendarDisconnectedBy::Admin,
        )
        .await
        .map_err(|error| database_error(error, state.lock_timeout))
    }
    .await;
    let removal = end_guarded(tx, outcome, state.lock_timeout).await?;
    connections::revoke(context, ctx.tenant_scope(), removal).await;
    Ok(StatusCode::NO_CONTENT)
}
