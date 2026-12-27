//! API keys (spec §7.7, ADR 0003 §4).
//!
//! An API key is an organization credential with one grant: organization-wide `admin`, or one
//! of the supported roles in one business unit. The full key (`tlv_<key_id>_<secret>`) is in the creation
//! response only; lists show its display prefix `tlv_<key_id>`, which cannot authenticate, and
//! only the SHA-256 of the secret is stored. Every operation needs `api_keys.manage`, which only
//! owner and admin users hold: a key can never manage keys.
//!
//! The checks run in the order of every team route ([`crate::routes::team`]): IDs resolved in the
//! caller's organization (`404`), the permission (`403`), validation (`422`), then the
//! organization's invariants (`409`). Both editions accept the same key grants.
//!
//! Each handler records the session's activity from its result, once the operation's locks have
//! ended: for a success, and for a refusal that came after the session was accepted, a refused
//! body included (spec §7.1 step 4, ADR 0007 §1). An API key that calls these routes records no
//! use (§7.7).
//!
//! Security events (spec §4) are logged at `info` with the event name, IDs, outcome, and
//! `trace_id`; never the key, its secret, or its name.

use std::time::Duration;

use ats_core::auth::api_keys::{
    self, GrantRole, Guard, IssueRequest, KeyWriteError, MAX_NAME_CHARS, Revocation, StoredGrant,
};
use ats_core::auth::permissions::{ApiKeyGrant, BusinessUnitRole, OrgPermission};
use ats_core::db::DbError;
use ats_core::ids::{ApiKeyId, BusinessUnitId};
use ats_core::repo;
use ats_core::repo::api_keys::ApiKey;
use ats_core::repo::business_units::BusinessUnit;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, DeferredSession};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::team::{credential_accepted, path_id};

const NAME_TAKEN: &str = "An API key that is not revoked already has this name.";

/// The role recorded for an API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyRoleName {
    /// Organization-wide: the admin's permissions except `api_keys.manage`,
    /// `llm_credentials.manage`, and `privacy.manage`.
    Admin,
    Recruiter,
    HiringManager,
    Interviewer,
    /// A stored unsupported grant. Visible to administrators for revocation.
    ClientReviewer,
}

/// The grant recorded for an API key.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ApiKeyGrantBody {
    pub role: ApiKeyRoleName,
    /// The unit of a business unit role; absent or `null` for `admin`.
    #[schema(value_type = Option<String>, format = "uuid")]
    pub business_unit_id: Option<Uuid>,
}

/// The grant as the API shows it.
pub(crate) fn grant_body(grant: StoredGrant) -> ApiKeyGrantBody {
    let role = match grant.role {
        GrantRole::Admin => ApiKeyRoleName::Admin,
        GrantRole::Unit(BusinessUnitRole::Recruiter) => ApiKeyRoleName::Recruiter,
        GrantRole::Unit(BusinessUnitRole::HiringManager) => ApiKeyRoleName::HiringManager,
        GrantRole::Unit(BusinessUnitRole::Interviewer) => ApiKeyRoleName::Interviewer,
        GrantRole::Unit(BusinessUnitRole::ClientReviewer) => ApiKeyRoleName::ClientReviewer,
    };
    ApiKeyGrantBody {
        role,
        business_unit_id: grant.business_unit_id.map(BusinessUnitId::as_uuid),
    }
}

/// An API key, without the key itself.
#[derive(Debug, Serialize, ToSchema)]
pub struct ApiKeyBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    /// `tlv_<key_id>`: identifies the key and cannot authenticate.
    pub display_prefix: String,
    pub grant: ApiKeyGrantBody,
    /// The user who created the key. The key keeps working when that user is deactivated.
    #[schema(value_type = String, format = "uuid")]
    pub created_by: Uuid,
    #[schema(format = "date-time")]
    pub created_at: String,
    /// Recorded at most once per minute; `null` until the key is first used.
    #[schema(format = "date-time")]
    pub last_used_at: Option<String>,
    /// `null` for a key that does not expire.
    #[schema(format = "date-time")]
    pub expires_at: Option<String>,
    /// `null` until the key is revoked.
    #[schema(format = "date-time")]
    pub revoked_at: Option<String>,
    /// The unit's inbound relay key: it can post mailed-in messages and nothing else.
    pub inbound_email_relay: bool,
}

/// The organization's API keys.
#[derive(Debug, Serialize, ToSchema)]
pub struct ApiKeyList {
    /// Newest first, revoked and expired keys included.
    pub api_keys: Vec<ApiKeyBody>,
}

/// The roles that either edition can issue to an API key.
#[derive(Clone, Copy, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CreateApiKeyRole {
    Admin,
    Recruiter,
    HiringManager,
    Interviewer,
}

impl CreateApiKeyRole {
    fn unit_role(self) -> Option<BusinessUnitRole> {
        match self {
            Self::Admin => None,
            Self::Recruiter => Some(BusinessUnitRole::Recruiter),
            Self::HiringManager => Some(BusinessUnitRole::HiringManager),
            Self::Interviewer => Some(BusinessUnitRole::Interviewer),
        }
    }
}

/// Organization-wide `admin` or one supported role in a business unit.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateApiKeyGrant {
    pub role: CreateApiKeyRole,
    /// The unit of a business unit role; absent or `null` for `admin`.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub business_unit_id: Option<Uuid>,
}

/// A new API key.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateApiKey {
    /// 1 to 80 characters after trimming, unique among the organization's keys that are not
    /// revoked.
    pub name: String,
    pub grant: CreateApiKeyGrant,
    /// An RFC 3339 timestamp in the future; absent or `null` for a key that does not expire.
    #[serde(default)]
    #[schema(format = "date-time")]
    pub expires_at: Option<String>,
    /// Makes this the unit's inbound relay key, which holds no permission and reaches only
    /// `POST …/inbound-email`. Needs a business unit grant; one unit has at most one that is not
    /// revoked.
    #[serde(default)]
    pub inbound_email_relay: bool,
}

/// A created API key and the full key, shown this once.
// `Debug` never shows the key.
#[derive(Serialize, ToSchema)]
pub struct CreatedApiKey {
    pub api_key: ApiKeyBody,
    /// `tlv_<key_id>_<secret>`, returned only in this response:
    /// it is never stored or shown again.
    pub key: String,
}

impl std::fmt::Debug for CreatedApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedApiKey")
            .field("api_key", &self.api_key)
            .field("key", &"[REDACTED]")
            .finish()
    }
}

pub fn body(key: ApiKey) -> ApiKeyBody {
    ApiKeyBody {
        id: key.id.as_uuid(),
        display_prefix: key.display_prefix,
        grant: grant_body(key.grant),
        created_by: key.created_by.as_uuid(),
        created_at: key.created_at.to_string(),
        last_used_at: key.last_used_at.map(|at| at.to_string()),
        expires_at: key.expires_at.map(|at| at.to_string()),
        revoked_at: key.revoked_at.map(|at| at.to_string()),
        name: key.name,
        inbound_email_relay: key.inbound_email_relay,
    }
}

/// A key name: 1 to 80 characters after trimming, no control characters. Returns it trimmed.
fn valid_name(value: &str) -> Result<String, FieldError> {
    let trimmed = value.trim();
    let chars = trimmed.chars().count();
    if chars == 0 || chars > MAX_NAME_CHARS {
        return Err(FieldError::with_code(
            "/name",
            "name.invalid_length",
            "The name must be 1 to 80 characters long.",
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(FieldError::with_code(
            "/name",
            "name.control_characters",
            "The name must not contain control characters.",
        ));
    }
    Ok(trimmed.to_owned())
}

/// The grant a request asks for, its unit loaded, before validation.
struct RequestedGrant {
    role: CreateApiKeyRole,
    unit: Option<BusinessUnit>,
}

impl RequestedGrant {
    /// Loads the unit in the caller's organization without taking a write lock.
    async fn resolve(
        tx: &mut ats_core::tenancy::TenantTx,
        grant: &CreateApiKeyGrant,
    ) -> Result<Self, ApiError> {
        let unit = match grant.business_unit_id {
            Some(id) => {
                let unit = repo::business_units::get(tx, BusinessUnitId::from_uuid(id))
                    .await?
                    .ok_or(ApiError::NotFound)?;
                Some(unit)
            }
            None => None,
        };
        Ok(Self {
            role: grant.role,
            unit,
        })
    }

    /// Admin has no unit. A business unit role needs exactly one active unit.
    fn validate(self) -> Result<ApiKeyGrant, FieldError> {
        match (self.role.unit_role(), self.unit) {
            (None, None) => Ok(ApiKeyGrant::OrganizationAdmin),
            (None, Some(_)) => Err(FieldError::with_code(
                "/grant/business_unit_id",
                "grant.business_unit_id.not_allowed",
                "An admin key acts in the whole organization and names no business unit.",
            )),
            (Some(_), None) => Err(FieldError::with_code(
                "/grant/business_unit_id",
                "grant.business_unit_id.required",
                "A business unit role needs the business unit it acts in.",
            )),
            (Some(role), Some(unit)) => Ok(ApiKeyGrant::BusinessUnit {
                business_unit_id: unit.id,
                role,
            }),
        }
    }
}

/// An expiry in the future, or `None`.
fn valid_expiry(value: Option<&str>, now: Timestamp) -> Result<Option<Timestamp>, FieldError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let at: Timestamp = value.parse().map_err(|_| {
        FieldError::with_code(
            "/expires_at",
            "expires_at.invalid",
            "The expiry must be an RFC 3339 timestamp, such as 2027-01-31T00:00:00Z.",
        )
    })?;
    if at <= now {
        return Err(FieldError::with_code(
            "/expires_at",
            "expires_at.in_past",
            "The expiry must be in the future.",
        ));
    }
    Ok(Some(at))
}

fn write_error(error: KeyWriteError, lock_timeout: Duration) -> ApiError {
    match error {
        KeyWriteError::Unauthenticated => ApiError::Unauthenticated,
        KeyWriteError::Forbidden => ApiError::Forbidden,
        KeyWriteError::NotFound => ApiError::NotFound,
        KeyWriteError::UnsupportedGrant => ApiError::Validation(vec![FieldError::with_code(
            "/grant/role",
            "grant.unsupported_role",
            "The role cannot be granted to an API key.",
        )]),
        KeyWriteError::ArchivedUnit => ApiError::Validation(vec![FieldError::with_code(
            "/grant",
            "grant.archived_unit",
            "The business unit is archived and takes no new API keys.",
        )]),
        KeyWriteError::ExpiryPassed => ApiError::Validation(vec![FieldError::with_code(
            "/expires_at",
            "expires_at.in_past",
            "The expiry must be in the future.",
        )]),
        KeyWriteError::NameTaken => ApiError::Conflict { detail: NAME_TAKEN },
        KeyWriteError::RelayTaken => ApiError::Conflict {
            detail: "The business unit already has a relay key that is not revoked.",
        },
        KeyWriteError::Db(DbError::LockTimeout) => ApiError::lock_timeout(lock_timeout),
        KeyWriteError::Db(error) => error.into(),
    }
}

/// Create an API key.
///
/// Returns the full key `tlv_<key_id>_<secret>` in this response only. Its grant is
/// organization-wide `admin`, or `recruiter`, `hiring_manager`, or `interviewer` in one business
/// unit. Both editions accept the same roles. Needs `api_keys.manage`, which keys never hold.
#[utoipa::path(
    post,
    path = "/v1/api-keys",
    tag = "api-keys",
    operation_id = "createApiKey",
    request_body = CreateApiKey,
    responses(
        (status = 201, description = "Created. The only response that carries the full key.", body = CreatedApiKey),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `api_keys.manage`; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: the grant's business unit is not in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: a key that is not revoked already has this name.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `name.invalid_length`, `name.control_characters`, `grant.business_unit_id.not_allowed`, `grant.business_unit_id.required`, `grant.archived_unit`, `expires_at.invalid`, `expires_at.in_past`; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn create_api_key(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    caller: DeferredSession,
    request: Result<ApiJson<CreateApiKey>, ApiError>,
) -> Result<Response, ApiError> {
    let result = async {
        let ApiJson(request) = request?;
        issue_key(&state, &caller.0, request, trace_id(&request_id)).await
    }
    .await;
    if credential_accepted(&result) {
        caller.extend(&state).await;
    }
    result
}

async fn issue_key(
    state: &AppState,
    ctx: &AuthContext,
    request: CreateApiKey,
    trace_id: &str,
) -> Result<Response, ApiError> {
    let mut tx = ctx.tenant_tx().await?;
    let requested = RequestedGrant::resolve(&mut tx, &request.grant).await?;
    tx.commit().await?;
    ctx.require(OrgPermission::ApiKeysManage)?;

    let now = state.clock.now();
    let mut errors = Vec::new();
    let name = valid_name(&request.name).map_err(|e| errors.push(e)).ok();
    let grant = requested.validate().map_err(|e| errors.push(e)).ok();
    let expires_at = valid_expiry(request.expires_at.as_deref(), now)
        .map_err(|e| errors.push(e))
        .ok();
    let (Some(name), Some(grant), Some(expires_at)) = (name, grant, expires_at) else {
        return Err(ApiError::Validation(errors));
    };
    if request.inbound_email_relay && !matches!(grant, ApiKeyGrant::BusinessUnit { .. }) {
        return Err(ApiError::Validation(vec![FieldError::with_code(
            "/inbound_email_relay",
            "inbound_email_relay.business_unit_required",
            "A relay key belongs to one business unit.",
        )]));
    }
    // `api_keys.manage` is users-only, so only a session reaches the write.
    let session = ctx.session().ok_or(ApiError::Forbidden)?.clone();
    let result = api_keys::issue(
        &state.pool,
        &session,
        IssueRequest {
            name: &name,
            grant,
            expires_at,
            inbound_email_relay: request.inbound_email_relay,
        },
        Guard {
            clock: state.clock.as_ref(),
            lock_timeout: state.lock_timeout,
        },
    )
    .await;
    if let Ok(issued) = &result {
        tracing::info!(
            event = "api_key.created",
            outcome = "success",
            organization_id = %ctx.organization_id,
            user_id = %session.user_id(),
            api_key_id = %issued.key.id,
            grant = issued.key.grant.role.as_str(),
            business_unit_id = ?issued.key.grant.business_unit_id,
            trace_id,
            "security event"
        );
    }
    let api_keys::Issued { key, token } =
        result.map_err(|error| write_error(error, state.lock_timeout))?;
    let mut response = (
        StatusCode::CREATED,
        Json(CreatedApiKey {
            api_key: body(key),
            key: token.expose().to_owned(),
        }),
    )
        .into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// List API keys.
///
/// Every key of the organization, newest first, revoked and expired ones included. Never the key
/// itself: the display prefix `tlv_<key_id>` identifies it. Needs `api_keys.manage`.
#[utoipa::path(
    get,
    path = "/v1/api-keys",
    tag = "api-keys",
    operation_id = "listApiKeys",
    responses(
        (status = 200, description = "The organization's keys, without their secrets.", body = ApiKeyList),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `api_keys.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_api_keys(
    State(state): State<AppState>,
    caller: DeferredSession,
) -> Result<Json<ApiKeyList>, ApiError> {
    let result = list_keys(&caller.0).await;
    if credential_accepted(&result) {
        caller.extend(&state).await;
    }
    result
}

async fn list_keys(ctx: &AuthContext) -> Result<Json<ApiKeyList>, ApiError> {
    ctx.require(OrgPermission::ApiKeysManage)?;
    let mut tx = ctx.tenant_tx().await?;
    let keys = repo::api_keys::list(&mut tx).await?;
    tx.commit().await?;
    Ok(Json(ApiKeyList {
        api_keys: keys.into_iter().map(body).collect(),
    }))
}

/// Revoke an API key.
///
/// Idempotent: revoking a
/// revoked key changes nothing and still answers `204`. Needs `api_keys.manage`.
#[utoipa::path(
    delete,
    path = "/v1/api-keys/{api_key_id}",
    tag = "api-keys",
    operation_id = "revokeApiKey",
    params(("api_key_id" = String, Path, format = "uuid", description = "The key's ID (not its key ID).")),
    responses(
        (status = 204, description = "Revoked, now or before."),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `api_keys.manage`; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no key with this ID in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn revoke_api_key(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    caller: DeferredSession,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let result = revoke_key(&state, &caller.0, &raw_id, trace_id(&request_id)).await;
    if credential_accepted(&result) {
        caller.extend(&state).await;
    }
    result
}

async fn revoke_key(
    state: &AppState,
    ctx: &AuthContext,
    raw_id: &str,
    trace_id: &str,
) -> Result<StatusCode, ApiError> {
    let id = ApiKeyId::from_uuid(path_id(raw_id)?);
    let mut tx = ctx.tenant_tx().await?;
    repo::api_keys::get(&mut tx, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    ctx.require(OrgPermission::ApiKeysManage)?;
    // `api_keys.manage` is users-only, so only a session reaches the write.
    let session = ctx.session().ok_or(ApiError::Forbidden)?.clone();
    let result = api_keys::revoke(
        &state.pool,
        &session,
        id,
        Guard {
            clock: state.clock.as_ref(),
            lock_timeout: state.lock_timeout,
        },
    )
    .await;
    if matches!(result, Ok(Revocation::Revoked)) {
        tracing::info!(
            event = "api_key.revoked",
            outcome = "success",
            organization_id = %ctx.organization_id,
            user_id = %session.user_id(),
            api_key_id = %id,
            trace_id,
            "security event"
        );
    }
    result
        .map(|_| StatusCode::NO_CONTENT)
        .map_err(|error| write_error(error, state.lock_timeout))
}
