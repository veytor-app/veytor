//! MCP keys (MCP spec §7.3, ADR 0020 B1).
//!
//! A user creates, lists, and revokes their own keys (`mcp_keys.manage_own`); a holder of
//! `api_keys.manage` lists and revokes every key of the organization. Every route needs a signed
//! in person: an API key never manages MCP keys, and an MCP key is no key here.
//!
//! Creating a key takes the current password, verified and throttled as a password change does.
//! Security events hold IDs, outcomes, and `trace_id` only, never the key or its name.

use std::time::Duration;

use crate::error::Query;
use ats_core::auth::api_keys::{ApiKeyToken, Guard, MAX_NAME_CHARS};
use ats_core::auth::mcp_keys::{self, IssueError, IssueRequest, McpKeyError};
use ats_core::auth::password::Verification;
use ats_core::auth::permissions::OrgPermission;
use ats_core::auth::sessions::SessionPrincipal;
use ats_core::auth::throttle::LoginThrottle;
use ats_core::db::DbError;
use ats_core::ids::ApiKeyId;
use ats_core::privacy::audit::TraceId;
use ats_core::repo;
use ats_core::repo::mcp_keys::{KeyPosition, McpKey};
use ats_core::secret::Secret;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, ClientIp};
use crate::emails;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::password_reset::reserve_password_attempt;
use crate::routes::team::{database_error, path_id};

/// The page size of the organization's list.
const PAGE: u32 = 50;

/// A new MCP key.
// `Debug` is not derived: the request holds the password.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateMcpKey {
    /// 1 to 80 characters after trimming. Names need not be unique.
    pub name: String,
    /// An RFC 3339 timestamp after now and at most 90 days ahead.
    #[schema(format = "date-time")]
    pub expires_at: String,
    /// The signed-in user's password.
    pub current_password: String,
}

/// A created MCP key with the full key, shown this once.
#[derive(Serialize, ToSchema)]
pub struct CreatedMcpKey {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    /// `tlv_<key_id>`: identifies the key and cannot authenticate.
    pub display_prefix: String,
    #[schema(format = "date-time")]
    pub expires_at: String,
    #[schema(format = "date-time")]
    pub created_at: String,
    /// `tlv_<key_id>_<secret>`, returned only in this response.
    pub key: String,
}

/// An MCP key of the signed-in user.
#[derive(Serialize, ToSchema)]
pub struct McpKeyBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    pub display_prefix: String,
    #[schema(format = "date-time")]
    pub created_at: String,
    /// Recorded at most once per minute; `null` until the key is first used.
    #[schema(format = "date-time")]
    pub last_used_at: Option<String>,
    #[schema(format = "date-time")]
    pub expires_at: String,
    /// `null` until the key is revoked.
    #[schema(format = "date-time")]
    pub revoked_at: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct McpKeyList {
    /// Newest first, revoked and expired keys included.
    pub items: Vec<McpKeyBody>,
}

/// The user an MCP key acts as.
#[derive(Serialize, ToSchema)]
pub struct McpKeyUser {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub display_name: String,
}

/// An MCP key of the organization.
#[derive(Serialize, ToSchema)]
pub struct OrganizationMcpKeyBody {
    #[serde(flatten)]
    pub key: McpKeyBody,
    pub user: McpKeyUser,
}

#[derive(Serialize, ToSchema)]
pub struct OrganizationMcpKeyList {
    /// Newest first.
    pub items: Vec<OrganizationMcpKeyBody>,
    /// Pass it as `cursor` for the next page; `null` on the last page.
    pub next_cursor: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct McpKeysQuery {
    /// The `next_cursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

fn key_body(key: McpKey) -> McpKeyBody {
    McpKeyBody {
        id: key.id.as_uuid(),
        name: key.name,
        display_prefix: key.display_prefix,
        created_at: key.created_at.to_string(),
        last_used_at: key.last_used_at.map(|at| at.to_string()),
        expires_at: key.expires_at.to_string(),
        revoked_at: key.revoked_at.map(|at| at.to_string()),
    }
}

/// The signed-in person, or `403 forbidden` for a key.
fn session(ctx: &AuthContext) -> Result<SessionPrincipal, ApiError> {
    ctx.require_user_session()?;
    ctx.session().cloned().ok_or(ApiError::Forbidden)
}

/// `403 forbidden` unless the user holds `mcp_keys.manage_own` now.
async fn require_manage_own(ctx: &AuthContext, session: &SessionPrincipal) -> Result<(), ApiError> {
    let mut tx = ctx.tenant_tx().await?;
    let allowed = mcp_keys::may_manage_own(&mut tx, session.user_id(), session.org_role()).await?;
    tx.commit().await?;
    if allowed {
        Ok(())
    } else {
        Err(ApiError::Forbidden)
    }
}

fn invalid(field: &str, code: &str, message: &str) -> FieldError {
    FieldError::with_code(format!("/{field}"), format!("{field}.{code}"), message)
}

fn expiry_in_past() -> FieldError {
    invalid("expires_at", "in_past", "The expiry must be in the future.")
}

fn expiry_too_far() -> FieldError {
    invalid(
        "expires_at",
        "too_far",
        "The expiry must be at most 90 days ahead.",
    )
}

/// The trimmed name and the expiry, or every problem of the two. `now` refuses a hopeless expiry
/// before a password attempt is spent; the write decides again on its own clock reading.
fn validate(request: &CreateMcpKey, now: Timestamp) -> Result<(String, Timestamp), ApiError> {
    let mut errors = Vec::new();
    let name = request.name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        errors.push(invalid(
            "name",
            "invalid_length",
            "The name must be 1 to 80 characters.",
        ));
    } else if name.chars().any(char::is_control) {
        errors.push(invalid(
            "name",
            "control_characters",
            "The name must not hold control characters.",
        ));
    }
    let expires_at = match request.expires_at.parse::<Timestamp>() {
        Ok(at) if at <= now => {
            errors.push(expiry_in_past());
            None
        }
        Ok(at) if at > mcp_keys::latest_expiry(now) => {
            errors.push(expiry_too_far());
            None
        }
        Ok(at) => Some(at),
        Err(_) => {
            errors.push(invalid(
                "expires_at",
                "invalid",
                "The expiry must be an RFC 3339 timestamp.",
            ));
            None
        }
    };
    match expires_at {
        Some(at) if errors.is_empty() => Ok((name.to_owned(), at)),
        _ => Err(ApiError::Validation(errors)),
    }
}

fn write_error(error: McpKeyError, lock_timeout: Duration) -> ApiError {
    match error {
        McpKeyError::Unauthenticated => ApiError::Unauthenticated,
        McpKeyError::PasswordChanged => ApiError::InvalidCredentials,
        McpKeyError::Forbidden => ApiError::Forbidden,
        McpKeyError::NotFound => ApiError::NotFound,
        McpKeyError::Limit => ApiError::McpKeyLimit,
        McpKeyError::ExpiryPassed => ApiError::Validation(vec![expiry_in_past()]),
        McpKeyError::ExpiryTooFar => ApiError::Validation(vec![expiry_too_far()]),
        McpKeyError::Db(error @ DbError::LockTimeout) => database_error(error, lock_timeout),
        McpKeyError::Db(error) => error.into(),
    }
}

/// Create an MCP key.
///
/// The key acts as the signed-in user, on `/mcp` only, until it expires or is revoked. Returns
/// the full key in this response only. Needs `mcp_keys.manage_own` and the current password; a
/// wrong one counts toward the sign-in limits. The user is told by email.
#[utoipa::path(
    post,
    path = "/v1/me/mcp-keys",
    tag = "mcp-keys",
    operation_id = "createMcpKey",
    request_body = CreateMcpKey,
    responses(
        (status = 201, description = "Created. The only response that carries the full key.", body = CreatedMcpKey),
        (status = 401, description = "Unauthenticated: no live user session; or Invalid Credentials: the current password is wrong.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `mcp_keys.manage_own`, is an API key, or has no password (`code` `password-required`); or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: 5 live keys already (`code` `mcp_keys.limit`).", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `name.invalid_length`, `name.control_characters`, `expires_at.invalid`, `expires_at.in_past`, `expires_at.too_far`; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate Limited: too many failed password attempts. The password was not checked.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the limit resets."))),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn create_mcp_key(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ClientIp(client_ip): ClientIp,
    ctx: AuthContext,
    ApiJson(request): ApiJson<CreateMcpKey>,
) -> Result<Response, ApiError> {
    let trace_id = trace_id(&request_id);
    let session = session(&ctx)?;
    // Before the password is looked at: a caller without the permission learns nothing about it.
    require_manage_own(&ctx, &session).await?;
    let mut tx = ctx.tenant_tx().await?;
    let organization = repo::organizations::current(&mut tx)
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    let user = repo::users::get(&mut tx, session.user_id())
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    let stored = repo::users::password_hash(&mut tx, session.user_id())
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    tx.commit().await?;
    // Before anything is counted or written: a user without a password proves nothing with one.
    let stored = stored.ok_or(ApiError::PasswordRequired)?;
    let (name, expires_at) = validate(&request, state.clock.now())?;

    let reservation = reserve_password_attempt(
        &state,
        &session,
        &organization.slug,
        &user.email,
        client_ip,
        trace_id,
    )
    .await?;
    let passwords = state.passwords.clone();
    let current = Secret::new(request.current_password);
    let verify_against = stored.clone();
    let verification: Verification = tokio::task::spawn_blocking(move || {
        passwords.verify(current.expose(), Some(&verify_against))
    })
    .await
    .map_err(ApiError::internal)?;
    if !verification.matched {
        tracing::info!(
            event = "mcp_key.created",
            outcome = "failure",
            organization_id = %session.organization_id(),
            user_id = %session.user_id(),
            trace_id,
            "security event"
        );
        return Err(ApiError::InvalidCredentials);
    }
    let issued = mcp_keys::issue(
        &state.pool,
        &session,
        IssueRequest {
            name: &name,
            expires_at,
            verified_hash: &stored,
            trace_id: TraceId::parse(trace_id),
        },
        Guard {
            clock: state.clock.as_ref(),
            lock_timeout: state.lock_timeout,
        },
    )
    .await;
    // The password is proven only once the write compared it with the stored hash. Before that,
    // this attempt is given back and earlier failures stay; a changed password stays counted.
    let throttle = LoginThrottle::new(state.pool.clone());
    match &issued {
        Ok(_) | Err(IssueError::AfterMatch(_)) => throttle.succeeded(reservation).await?,
        Err(IssueError::BeforeComparison(_)) => throttle.release_attempt(reservation).await?,
        Err(IssueError::PasswordChanged) => {}
    }
    let issued = issued.map_err(|error| {
        let error = match error {
            IssueError::BeforeComparison(error) | IssueError::AfterMatch(error) => error,
            IssueError::PasswordChanged => McpKeyError::PasswordChanged,
        };
        write_error(error, state.lock_timeout)
    })?;
    tracing::info!(
        event = "mcp_key.created",
        outcome = "success",
        organization_id = %session.organization_id(),
        user_id = %session.user_id(),
        api_key_id = %issued.key.id,
        trace_id,
        "security event"
    );
    notify(&state, &user, organization.name, &issued.key, trace_id);

    let mut response = (
        StatusCode::CREATED,
        Json(CreatedMcpKey {
            id: issued.key.id.as_uuid(),
            name: issued.key.name,
            display_prefix: issued.key.display_prefix,
            expires_at: issued.key.expires_at.to_string(),
            created_at: issued.key.created_at.to_string(),
            key: ApiKeyToken::expose(&issued.token).to_owned(),
        }),
    )
        .into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Tells the user by email that a key was created, after the commit and outside the request: a
/// failed send keeps the key and is logged without any key material.
fn notify(
    state: &AppState,
    user: &repo::users::User,
    organization_name: String,
    key: &McpKey,
    trace_id: &str,
) {
    let api_key_id = key.id;
    let trace_id = trace_id.to_owned();
    let Some(sender) = state.email.clone() else {
        tracing::warn!(
            event = "mcp_key.notice",
            outcome = "email_not_configured",
            api_key_id = %api_key_id,
            trace_id,
            "security event"
        );
        return;
    };
    let email = emails::mcp_key_created(&emails::McpKeyCreated {
        api_key_id,
        to: &user.email,
        display_name: &user.display_name,
        organization_name: &organization_name,
        name: &key.name,
        expires_at: key.expires_at,
    });
    state.background.spawn(async move {
        let sent = match email {
            Ok(email) => sender.send(email).await.map(|_| ()),
            Err(err) => Err(err),
        };
        if let Err(err) = sent {
            tracing::warn!(
                event = "mcp_key.notice",
                outcome = err.kind(),
                api_key_id = %api_key_id,
                trace_id,
                "security event"
            );
        }
    });
}

/// List your MCP keys.
///
/// Needs `mcp_keys.manage_own`.
#[utoipa::path(
    get,
    path = "/v1/me/mcp-keys",
    tag = "mcp-keys",
    operation_id = "listMyMcpKeys",
    responses(
        (status = 200, description = "Your keys.", body = McpKeyList),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `mcp_keys.manage_own` or is an API key.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_my_mcp_keys(ctx: AuthContext) -> Result<Json<McpKeyList>, ApiError> {
    let session = session(&ctx)?;
    require_manage_own(&ctx, &session).await?;
    let mut tx = ctx.tenant_tx().await?;
    let keys = repo::mcp_keys::list_for_user(&mut tx, session.user_id()).await?;
    tx.commit().await?;
    Ok(Json(McpKeyList {
        items: keys.into_iter().map(key_body).collect(),
    }))
}

/// Revoke one of your MCP keys.
///
/// Idempotent. Needs `mcp_keys.manage_own`.
#[utoipa::path(
    delete,
    path = "/v1/me/mcp-keys/{mcp_key_id}",
    tag = "mcp-keys",
    operation_id = "revokeMyMcpKey",
    params(("mcp_key_id" = String, Path, format = "uuid", description = "The key's ID.")),
    responses(
        (status = 204, description = "Revoked, now or before."),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `mcp_keys.manage_own` or is an API key; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: you have no MCP key with this ID.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn revoke_my_mcp_key(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = ApiKeyId::from_uuid(path_id(&raw_id)?);
    let session = session(&ctx)?;
    let trace_id = trace_id(&request_id);
    mcp_keys::revoke_own(
        &state.pool,
        &session,
        id,
        TraceId::parse(trace_id),
        Guard {
            clock: state.clock.as_ref(),
            lock_timeout: state.lock_timeout,
        },
    )
    .await
    .map_err(|error| write_error(error, state.lock_timeout))?;
    Ok(StatusCode::NO_CONTENT)
}

/// List the organization's MCP keys.
///
/// Needs `api_keys.manage`.
#[utoipa::path(
    get,
    path = "/v1/mcp-keys",
    tag = "mcp-keys",
    operation_id = "listMcpKeys",
    params(McpKeysQuery),
    responses(
        (status = 200, description = "A page of keys.", body = OrganizationMcpKeyList),
        (status = 400, description = "Malformed Request: `cursor` is not one this API returned.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `api_keys.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_mcp_keys(
    ctx: AuthContext,
    Query(query): Query<McpKeysQuery>,
) -> Result<Json<OrganizationMcpKeyList>, ApiError> {
    ctx.require(OrgPermission::ApiKeysManage)?;
    let after = query
        .cursor
        .as_deref()
        .map(|text| decode_cursor(text).ok_or(ApiError::MalformedQuery))
        .transpose()?;
    let mut tx = ctx.tenant_tx().await?;
    let mut keys = repo::mcp_keys::page(&mut tx, after, PAGE + 1).await?;
    tx.commit().await?;
    let more = keys.len() > PAGE as usize;
    keys.truncate(PAGE as usize);
    let next_cursor = keys
        .last()
        .filter(|_| more)
        .map(|key| format!("{}_{}", key.created_at.as_microsecond(), key.id.as_uuid()));
    Ok(Json(OrganizationMcpKeyList {
        items: keys
            .into_iter()
            .map(|key| OrganizationMcpKeyBody {
                user: McpKeyUser {
                    id: key.user_id.as_uuid(),
                    display_name: key.user_display_name.clone(),
                },
                key: key_body(key),
            })
            .collect(),
        next_cursor,
    }))
}

fn decode_cursor(text: &str) -> Option<KeyPosition> {
    let (micros, id) = text.split_once('_')?;
    Some(KeyPosition {
        created_at: Timestamp::from_microsecond(micros.parse().ok()?).ok()?,
        id: ApiKeyId::from_uuid(Uuid::try_parse(id).ok()?),
    })
}

/// Revoke any MCP key of the organization.
///
/// Idempotent. Needs `api_keys.manage`.
#[utoipa::path(
    delete,
    path = "/v1/mcp-keys/{mcp_key_id}",
    tag = "mcp-keys",
    operation_id = "revokeMcpKey",
    params(("mcp_key_id" = String, Path, format = "uuid", description = "The key's ID.")),
    responses(
        (status = 204, description = "Revoked, now or before."),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `api_keys.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no MCP key with this ID in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn revoke_mcp_key(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = ApiKeyId::from_uuid(path_id(&raw_id)?);
    ctx.require(OrgPermission::ApiKeysManage)?;
    let session = session(&ctx)?;
    mcp_keys::revoke_any(
        &state.pool,
        &session,
        id,
        TraceId::parse(trace_id(&request_id)),
        Guard {
            clock: state.clock.as_ref(),
            lock_timeout: state.lock_timeout,
        },
    )
    .await
    .map_err(|error| write_error(error, state.lock_timeout))?;
    Ok(StatusCode::NO_CONTENT)
}
