//! Users and their memberships (spec §5.3, §5.4, §7.5): list, rename, change roles and
//! business unit memberships, deactivate, and reactivate.
//!
//! The organization always keeps at least one active owner: demoting or deactivating the last
//! one is `409 conflict`, and nobody deactivates themselves. These checks run with the
//! organization's row locked, so two concurrent changes cannot both pass them. Deactivating a
//! user ends every session of theirs in the same transaction, before the response is sent.
//!
//! Security events (spec §4) are logged at `info` with IDs only: never an email or a name.

use std::collections::BTreeMap;

use crate::error::Query;
use ats_core::auth::access_version::access_version;
use ats_core::auth::mcp_keys;
use ats_core::auth::permissions::{BusinessUnitRole, OrgPermission};
use ats_core::auth::team::{self, Standing};
use ats_core::auth::{OrgRole, UserStatus, validate};
use ats_core::config_version;
use ats_core::extensions::license::EnterpriseModule;
use ats_core::gate_proposals;
use ats_core::ids::{BusinessUnitId, UserId};
use ats_core::privacy::audit::{self, CalendarDisconnectedBy, TraceId};
use ats_core::repo;
use ats_core::repo::users::User;
use ats_core::scheduling::connections;
use ats_core::tenancy::TenantTx;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, DeferredSession};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::{OrgRoleName, trace_id};
use crate::routes::calendar_connection;
use crate::routes::roles::{org_role, org_role_name};
use crate::routes::team::{
    MembershipBody, actor_fields, caller_error, check_membership_list, credential_accepted,
    database_error, end_guarded, invalid_field, membership_bodies, path_id, resolve_memberships,
};

const LAST_OWNER: &str =
    "This is the organization's last active owner; an organization keeps at least one.";
const SELF_DEACTIVATION: &str = "You cannot deactivate your own account.";

/// A user's status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UserStatusName {
    Active,
    Deactivated,
}

fn status_name(status: UserStatus) -> UserStatusName {
    match status {
        UserStatus::Active => UserStatusName::Active,
        UserStatus::Deactivated => UserStatusName::Deactivated,
    }
}

/// A user of the caller's organization.
#[derive(Serialize, ToSchema)]
pub struct UserBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    // Personal data: never log it.
    pub email: String,
    pub display_name: String,
    pub org_role: OrgRoleName,
    pub status: UserStatusName,
    /// The user's memberships in the business units the caller can read. Empty for owners and
    /// admins, who act in every unit.
    pub memberships: Vec<MembershipBody>,
    /// The version of the stored organization role and memberships. Send it back as
    /// `expected_access_version` to refuse a change made since this read. Opaque. `null` for a
    /// caller without `users.manage`.
    pub access_version: Option<String>,
    #[schema(format = "date-time")]
    pub last_sign_in_at: Option<String>,
    #[schema(format = "date-time")]
    pub created_at: String,
}

impl std::fmt::Debug for UserBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserBody")
            .field("id", &self.id)
            .field("email", &"[REDACTED]")
            .field("display_name", &"[REDACTED]")
            .field("org_role", &self.org_role)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// Users of the caller's organization.
#[derive(Debug, Serialize, ToSchema)]
pub struct UserList {
    /// By name.
    pub users: Vec<UserBody>,
}

/// Query parameters of the list.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListUsersQuery {
    /// Only users with this status. Default: every user.
    #[serde(default)]
    pub status: Option<UserStatusName>,
}

/// Query parameters of the membership replacement.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ReplaceMembershipsQuery {
    /// The `access_version` the caller saw. When the user's stored access has another version,
    /// the answer is `409 user-access-changed` and nothing is written, unless the requested set
    /// is already the stored one of a `member`.
    #[serde(default)]
    #[param(nullable = false)]
    pub expected_access_version: Option<String>,
}

/// Changes to a user. A missing member keeps its value.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateUser {
    /// 1 to 120 characters after trimming.
    #[serde(default)]
    #[schema(nullable = false)]
    pub display_name: Option<String>,
    /// Making or changing an owner needs `owners.manage`. Promoting a member to `admin` or
    /// `owner` removes their memberships.
    #[serde(default)]
    #[schema(nullable = false)]
    pub org_role: Option<OrgRoleName>,
    /// The `access_version` the caller saw. When the user's stored access has another version,
    /// the answer is `409 user-access-changed` and nothing changes, also when the requested
    /// role is already stored.
    #[serde(default)]
    #[schema(nullable = false)]
    pub expected_access_version: Option<String>,
}

impl std::fmt::Debug for UpdateUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateUser")
            .field(
                "display_name",
                &self.display_name.as_ref().map(|_| "[REDACTED]"),
            )
            .field("org_role", &self.org_role)
            .field("expected_access_version", &self.expected_access_version)
            .finish()
    }
}

/// An `expected_access_version` that no read can have given is `422`, before any lock.
fn check_version_form(expected: Option<&str>) -> Result<(), ApiError> {
    match expected {
        Some(value) if !config_version::is_well_formed(value) => {
            Err(ApiError::Validation(vec![FieldError::with_code(
                "/expected_access_version",
                "expected_access_version.invalid_format",
                "The access version is 64 lower-case hexadecimal characters.",
            )]))
        }
        _ => Ok(()),
    }
}

/// Whether the caller saw another state than the stored one. A caller that names no version
/// accepts any state.
fn is_stale(
    expected: Option<&str>,
    org_role: OrgRole,
    held: &BTreeMap<BusinessUnitId, BusinessUnitRole>,
) -> bool {
    expected.is_some_and(|expected| expected != access_version(org_role, held))
}

fn body(
    user: User,
    memberships: &BTreeMap<BusinessUnitId, BusinessUnitRole>,
    ctx: &AuthContext,
) -> UserBody {
    let visible = ctx.visible_business_units();
    // Over every stored membership, so only for a caller who manages users: for another one
    // memberships can be hidden, and the version would reveal a change of them.
    let version = ctx
        .require(OrgPermission::UsersManage)
        .is_ok()
        .then(|| access_version(user.org_role, memberships));
    let shown: BTreeMap<_, _> = memberships
        .iter()
        .filter(|(unit, _)| visible.contains(**unit))
        .map(|(unit, role)| (*unit, *role))
        .collect();
    UserBody {
        id: user.id.as_uuid(),
        email: user.email,
        display_name: user.display_name,
        org_role: org_role_name(user.org_role),
        status: status_name(user.status),
        memberships: membership_bodies(&shown),
        access_version: version,
        last_sign_in_at: user.last_sign_in_at.map(|at| at.to_string()),
        created_at: user.created_at.to_string(),
    }
}

/// One user as the caller sees them, read in `tx`.
async fn user_body(ctx: &AuthContext, tx: &mut TenantTx, id: UserId) -> Result<UserBody, ApiError> {
    let user = repo::users::get(tx, id).await?.ok_or(ApiError::NotFound)?;
    let memberships = repo::memberships::for_user(tx, id).await?;
    Ok(body(user, &memberships, ctx))
}

/// The audit actor of a caller read under the lock.
pub(crate) fn audit_actor(actor: team::Actor) -> audit::Actor {
    match actor {
        team::Actor::User(id) => audit::Actor::User(id),
        team::Actor::ApiKey(id) => audit::Actor::ApiKey(id),
    }
}

/// What the stored rows say the caller may do to a user of this role (spec §6.2, §7.5, P16):
/// `users.manage`, `owners.manage` for an owner, and an API key acts on `member` users only.
pub(crate) fn permit_target(standing: &Standing, target_role: OrgRole) -> Result<(), ApiError> {
    if !standing.has(OrgPermission::UsersManage) {
        return Err(ApiError::Forbidden);
    }
    if target_role == OrgRole::Owner && !standing.has(OrgPermission::OwnersManage) {
        return Err(ApiError::Forbidden);
    }
    if standing.is_api_key() && target_role != OrgRole::Member {
        return Err(ApiError::Forbidden);
    }
    Ok(())
}

/// The permission checks that need no lock (ADR 0007 §1): a request without `users.manage` is
/// `403` before any lock. Only a filter: the checks under the lock decide.
pub(crate) fn require_users_manage(ctx: &AuthContext) -> Result<(), ApiError> {
    Ok(ctx.require(OrgPermission::UsersManage)?)
}

/// A guarded user write: its transaction begins, takes the target's authorization lock when the
/// write reduces authorization (ADR 0014 A1), then the organization lock, and re-reads the
/// caller's credential on its stored rows (ADR 0007 §1, spec §7.5 user writes). `Standing` is what
/// those rows say; the request's `AuthContext` is never used to decide.
pub(crate) async fn begin_user_write(
    state: &AppState,
    ctx: &AuthContext,
    authorization_lock: Option<UserId>,
) -> Result<(TenantTx, Standing), ApiError> {
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    let lock = async {
        if let Some(user_id) = authorization_lock {
            repo::authorization::lock_user(&mut tx, user_id).await?;
        }
        repo::organizations::lock(&mut tx).await
    }
    .await;
    lock.map_err(|error| database_error(error, state.lock_timeout))?;
    let standing = team::recheck(&mut tx, &ctx.caller()?, state.clock.as_ref())
        .await
        .map_err(|error| caller_error(error, state.lock_timeout))?;
    Ok((tx, standing))
}

async fn keep_an_owner(tx: &mut TenantTx, user: &User) -> Result<(), ApiError> {
    if user.org_role == OrgRole::Owner
        && user.status == UserStatus::Active
        && repo::users::count_active_owners(tx).await? <= 1
    {
        return Err(ApiError::Conflict { detail: LAST_OWNER });
    }
    Ok(())
}

/// List users.
///
/// The users of the caller's organization by name, with their organization role, status, and
/// the memberships the caller can see. Needs `users.read`.
#[utoipa::path(
    get,
    path = "/v1/users",
    tag = "team",
    operation_id = "listUsers",
    params(ListUsersQuery),
    responses(
        (status = 200, description = "The users.", body = UserList),
        (status = 400, description = "Malformed Request: a query parameter has the wrong value.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.read`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_users(
    ctx: AuthContext,
    Query(query): Query<ListUsersQuery>,
) -> Result<Json<UserList>, ApiError> {
    ctx.require(OrgPermission::UsersRead)?;
    let status = query.status.map(|status| match status {
        UserStatusName::Active => UserStatus::Active,
        UserStatusName::Deactivated => UserStatus::Deactivated,
    });
    let mut tx = ctx.tenant_tx().await?;
    let users = repo::users::list(&mut tx, status).await?;
    let memberships = repo::memberships::all(&mut tx).await?;
    tx.commit().await?;
    let none = BTreeMap::new();
    Ok(Json(UserList {
        users: users
            .into_iter()
            .map(|user| {
                let held = memberships.get(&user.id).unwrap_or(&none);
                body(user, held, &ctx)
            })
            .collect(),
    }))
}

/// Change a user.
///
/// The display name and the organization role. Needs `users.manage`, and `owners.manage` when
/// the user is or becomes an owner. Promoting a member to `admin` or `owner` removes their
/// memberships; demoting to `member` leaves them with none until they are set. With
/// `expected_access_version`, a user whose access changed since that read is left as it is.
///
/// Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
#[utoipa::path(
    patch,
    path = "/v1/users/{user_id}",
    tag = "team",
    operation_id = "updateUser",
    params(("user_id" = String, Path, format = "uuid", description = "The user's ID.")),
    request_body = UpdateUser,
    responses(
        (status = 200, description = "The user after the change.", body = UserBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner; an API key on an owner or an admin, or promoting anyone to `admin` or `owner`; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such user in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: the change would leave the organization without an active owner; or User Access Changed: `expected_access_version` is out of date.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `display_name.invalid_length`, `display_name.control_characters`, `expected_access_version.invalid_format`; or a field is unknown or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock wait timed out (`Retry-After` says when to retry). Nothing changed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn update_user(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    caller: DeferredSession,
    Path(raw_id): Path<String>,
    request: Result<ApiJson<UpdateUser>, ApiError>,
) -> Result<Json<UserBody>, ApiError> {
    let result = async {
        let ApiJson(request) = request?;
        change_user(&state, &caller.0, &raw_id, request, trace_id(&request_id)).await
    }
    .await;
    if credential_accepted(&result) {
        caller.record_accepted(&state).await;
    }
    result
}

async fn change_user(
    state: &AppState,
    ctx: &AuthContext,
    raw_id: &str,
    request: UpdateUser,
    trace_id: &str,
) -> Result<Json<UserBody>, ApiError> {
    let id = UserId::from_uuid(path_id(raw_id)?);
    // Filters before any lock: the permission, and a request that would make an owner or an
    // admin, which an API key never does (P16, spec §6.2). The checks under the lock decide.
    require_users_manage(ctx)?;
    let requested_role = request.org_role.map(org_role);
    if requested_role == Some(OrgRole::Owner) {
        ctx.require(OrgPermission::OwnersManage)?;
    }
    if ctx.is_api_key() && requested_role.is_some_and(|role| role != OrgRole::Member) {
        return Err(ApiError::Forbidden);
    }
    let display_name = request
        .display_name
        .as_deref()
        .map(validate::name)
        .transpose()
        .map_err(|reason| {
            ApiError::Validation(vec![invalid_field(
                "/display_name",
                "display_name",
                reason,
                "The name",
            )])
        })?;
    let expected = request.expected_access_version.as_deref();
    check_version_form(expected)?;

    // The authorization lock comes before the organization row (ADR 0014 A1): a role change
    // reduces or changes the user's authorization.
    let (mut tx, standing) = begin_user_write(state, ctx, Some(id)).await?;
    let outcome = async {
        // The target's role is read here, under the organization lock (spec §7.5, ADR 0007 §1).
        let user = repo::users::get(&mut tx, id)
            .await?
            .ok_or(ApiError::NotFound)?;
        permit_target(&standing, user.org_role)?;
        let new_role = requested_role.unwrap_or(user.org_role);
        permit_target(&standing, new_role)?;
        // Also when the role is already stored: a success would hand the caller the new version,
        // and its membership write would then replace a set it has not seen.
        if expected.is_some() {
            let held = repo::memberships::for_user(&mut tx, user.id).await?;
            if is_stale(expected, user.org_role, &held) {
                return Err(ApiError::UserAccessChanged);
            }
        }
        let display_name = display_name.unwrap_or_else(|| user.display_name.clone());
        if new_role != OrgRole::Owner {
            keep_an_owner(&mut tx, &user).await?;
        }
        repo::users::update(&mut tx, user.id, &display_name, new_role)
            .await?
            .ok_or(ApiError::NotFound)?;
        let memberships_removed = if new_role == OrgRole::Member {
            0
        } else {
            repo::memberships::delete_for_user(&mut tx, user.id).await?
        };
        let updated = user_body(ctx, &mut tx, user.id).await?;
        Ok::<_, ApiError>((user, display_name, new_role, memberships_removed, updated))
    }
    .await;
    let (user, display_name, new_role, memberships_removed, updated) =
        end_guarded(tx, outcome, state.lock_timeout).await?;
    let actor = actor_fields(standing.actor);
    if display_name != user.display_name {
        tracing::info!(
            event = "team.user.display_name_changed",
            outcome = "success",
            organization_id = %ctx.organization_id,
            user_id = actor.user_id,
            api_key_id = actor.api_key_id,
            target_user_id = %user.id,
            trace_id,
            "security event"
        );
    }
    if new_role != user.org_role {
        tracing::info!(
            event = "team.user.role_changed",
            outcome = "success",
            organization_id = %ctx.organization_id,
            user_id = actor.user_id,
            api_key_id = actor.api_key_id,
            target_user_id = %user.id,
            from = user.org_role.as_str(),
            to = new_role.as_str(),
            memberships_removed,
            trace_id,
            "security event"
        );
    }
    Ok(Json(updated))
}

/// Replace a user's memberships.
///
/// The body is the complete new set: one role per business unit. Only `member` users have
/// memberships. Needs `users.manage`. Every business unit is looked up in the caller's
/// organization first: a unit of another organization is `404`. At most 100 entries, one per unit.
/// With `expected_access_version`, a set chosen from an out-of-date read is refused.
///
/// Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
#[utoipa::path(
    put,
    path = "/v1/users/{user_id}/memberships",
    tag = "team",
    operation_id = "replaceUserMemberships",
    params(("user_id" = String, Path, format = "uuid", description = "The user's ID."), ReplaceMembershipsQuery),
    request_body = Vec<MembershipBody>,
    responses(
        (status = 200, description = "The user with the new memberships.", body = UserBody),
        (status = 400, description = "Malformed Request: a query parameter has the wrong value.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner; an API key on an owner or an admin (checked before the `422`); Enterprise Feature: `client_reviewer` in the Community Edition; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: the user or a business unit is not in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "User Access Changed: `expected_access_version` is out of date. Nothing changed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `expected_access_version.invalid_format`, `memberships.not_member` (an owner or admin), `memberships.duplicate_unit`, `memberships.archived_unit`, `memberships.client_reviewer_not_external`; a list above 100 entries is `memberships.too_many`; or the body is not an array of memberships.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock wait timed out (`Retry-After` says when to retry). Nothing changed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn replace_user_memberships(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    caller: DeferredSession,
    Path(raw_id): Path<String>,
    Query(query): Query<ReplaceMembershipsQuery>,
    request: Result<ApiJson<Vec<MembershipBody>>, ApiError>,
) -> Result<Json<UserBody>, ApiError> {
    let result = async {
        let ApiJson(request) = request?;
        replace_memberships(
            &state,
            &caller.0,
            &raw_id,
            query.expected_access_version.as_deref(),
            request,
            trace_id(&request_id),
        )
        .await
    }
    .await;
    if credential_accepted(&result) {
        caller.record_accepted(&state).await;
    }
    result
}

async fn replace_memberships(
    state: &AppState,
    ctx: &AuthContext,
    raw_id: &str,
    expected: Option<&str>,
    request: Vec<MembershipBody>,
    trace_id: &str,
) -> Result<Json<UserBody>, ApiError> {
    let id = UserId::from_uuid(path_id(raw_id)?);
    require_users_manage(ctx)?;
    // The size and shape of the list are checked before any transaction, with no lock
    // (ADR 0007 §2 step 1).
    check_membership_list(&request, "")?;
    check_version_form(expected)?;
    let (mut tx, standing) = begin_user_write(state, ctx, Some(id)).await?;
    let outcome = async {
        let user = repo::users::get(&mut tx, id)
            .await?
            .ok_or(ApiError::NotFound)?;
        // One query resolves the whole list, whatever its length.
        let memberships = resolve_memberships(&mut tx, &request).await?;
        permit_target(&standing, user.org_role)?;
        // Compared with the stored rows, in this transaction: `AuthContext` drops inert ones.
        let held = repo::memberships::for_user(&mut tx, user.id).await?;
        // A set that is already stored is a resend after a lost answer: it takes nothing from
        // another write, so it goes on.
        if is_stale(expected, user.org_role, &held)
            && !(user.org_role == OrgRole::Member && memberships.requests(&held))
        {
            return Err(ApiError::UserAccessChanged);
        }
        memberships.check_license(
            ctx.enterprise_module(EnterpriseModule::WhiteLabelRpo),
            &held,
        )?;
        let memberships = memberships
            .validate(user.org_role, "")
            .map_err(ApiError::Validation)?;
        repo::memberships::replace_for_user(&mut tx, user.id, &memberships, standing.now).await?;
        let updated = user_body(ctx, &mut tx, user.id).await?;
        Ok::<_, ApiError>((user, memberships, updated))
    }
    .await;
    let (user, memberships, updated) = end_guarded(tx, outcome, state.lock_timeout).await?;
    let actor = actor_fields(standing.actor);
    tracing::info!(
        event = "team.user.memberships_changed",
        outcome = "success",
        organization_id = %ctx.organization_id,
        user_id = actor.user_id,
        api_key_id = actor.api_key_id,
        target_user_id = %user.id,
        memberships = memberships.len(),
        trace_id,
        "security event"
    );
    Ok(Json(updated))
}

/// Deactivate a user.
///
/// The user can no longer sign in, and every session of theirs ends before the response is
/// sent. Needs `users.manage`, and `owners.manage` for an owner. Nobody deactivates themselves,
/// and the last active owner stays. Their calendar connection is removed and its token revoked at
/// the provider; reactivation restores no connection, so they connect again.
///
/// Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
#[utoipa::path(
    post,
    path = "/v1/users/{user_id}/deactivate",
    tag = "team",
    operation_id = "deactivateUser",
    params(("user_id" = String, Path, format = "uuid", description = "The user's ID.")),
    responses(
        (status = 200, description = "The deactivated user; their sessions have ended.", body = UserBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner; an API key on an owner or an admin; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such user in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: the caller's own account, or the organization's last active owner.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock wait timed out (`Retry-After` says when to retry). Nothing changed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn deactivate_user(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    caller: DeferredSession,
    Path(raw_id): Path<String>,
) -> Result<Json<UserBody>, ApiError> {
    let result = deactivate(&state, &caller.0, &raw_id, trace_id(&request_id)).await;
    if credential_accepted(&result) {
        caller.record_accepted(&state).await;
    }
    result
}

async fn deactivate(
    state: &AppState,
    ctx: &AuthContext,
    raw_id: &str,
    trace_id: &str,
) -> Result<Json<UserBody>, ApiError> {
    let id = UserId::from_uuid(path_id(raw_id)?);
    require_users_manage(ctx)?;
    let (mut tx, standing) = begin_user_write(state, ctx, Some(id)).await?;
    let outcome = async {
        let user = repo::users::get(&mut tx, id)
            .await?
            .ok_or(ApiError::NotFound)?;
        permit_target(&standing, user.org_role)?;
        // Nobody deactivates their own account. A key has no account of its own: its creator is a
        // target like any other (spec §6.2).
        if !standing.is_api_key() && user.id == standing.responsible_user {
            return Err(ApiError::Conflict {
                detail: SELF_DEACTIVATION,
            });
        }
        keep_an_owner(&mut tx, &user).await?;
        let actor = audit_actor(standing.actor);
        let trace = TraceId::parse(trace_id);
        // Before the `users` write (the lock order of ADR 0020 B1). Reactivation restores no key.
        mcp_keys::revoke_all_for_user(&mut tx, user.id, actor, trace.clone(), standing.now).await?;
        repo::users::set_status(&mut tx, user.id, UserStatus::Deactivated).await?;
        let sessions_ended =
            repo::sessions::revoke_for_user(&mut tx, user.id, None, standing.now).await?;
        // Proposal rows come after session rows in the lock order (ADR 0020 B1).
        gate_proposals::cancel_for_user(&mut tx, user.id, standing.now).await?;
        // After the `users` write: a final store of the connect flow holds that row, then the
        // interviewer lock (ADR 0023 A2). Reactivation restores no connection.
        let calendar = connections::remove(
            &mut tx,
            calendar_connection::context(state, state.secrets.as_deref(), trace.as_ref()),
            user.id,
            actor,
            CalendarDisconnectedBy::Admin,
        )
        .await
        .map_err(|error| database_error(error, state.lock_timeout))?;
        let updated = user_body(ctx, &mut tx, user.id).await?;
        Ok::<_, ApiError>((user, sessions_ended, updated, calendar))
    }
    .await;
    let (user, sessions_ended, updated, calendar) =
        end_guarded(tx, outcome, state.lock_timeout).await?;
    let actor = actor_fields(standing.actor);
    tracing::info!(
        event = "team.user.deactivated",
        outcome = "success",
        organization_id = %ctx.organization_id,
        user_id = actor.user_id,
        api_key_id = actor.api_key_id,
        target_user_id = %user.id,
        sessions_ended,
        trace_id,
        "security event"
    );
    // After the event: a client may leave during the provider call. A provider error is logged
    // and never undoes the deactivation.
    let calendar_context = calendar_connection::context(state, state.secrets.as_deref(), None);
    connections::revoke(calendar_context, ctx.tenant_scope(), calendar).await;
    Ok(Json(updated))
}

/// Reactivate a user.
///
/// The user can sign in again with their password. Needs `users.manage`, and `owners.manage`
/// for an owner. No calendar connection is restored: the user connects again.
///
/// Only a user session issues or manages an `owner` or `admin` invitation, or changes or ends an owner or an admin: an API key acts on `member` users and `member` invitations only (spec §6.2).
#[utoipa::path(
    post,
    path = "/v1/users/{user_id}/reactivate",
    tag = "team",
    operation_id = "reactivateUser",
    params(("user_id" = String, Path, format = "uuid", description = "The user's ID.")),
    responses(
        (status = 200, description = "The active user.", body = UserBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `users.manage`, or `owners.manage` for an owner; an API key on an owner or an admin; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such user in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock wait timed out (`Retry-After` says when to retry). Nothing changed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn reactivate_user(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    caller: DeferredSession,
    Path(raw_id): Path<String>,
) -> Result<Json<UserBody>, ApiError> {
    let result = reactivate(&state, &caller.0, &raw_id, trace_id(&request_id)).await;
    if credential_accepted(&result) {
        caller.record_accepted(&state).await;
    }
    result
}

async fn reactivate(
    state: &AppState,
    ctx: &AuthContext,
    raw_id: &str,
    trace_id: &str,
) -> Result<Json<UserBody>, ApiError> {
    let id = UserId::from_uuid(path_id(raw_id)?);
    require_users_manage(ctx)?;
    // Reactivation grants authorization, so it takes no authorization lock (ADR 0014 A1).
    let (mut tx, standing) = begin_user_write(state, ctx, None).await?;
    let outcome = async {
        let user = repo::users::get(&mut tx, id)
            .await?
            .ok_or(ApiError::NotFound)?;
        permit_target(&standing, user.org_role)?;
        repo::users::set_status(&mut tx, user.id, UserStatus::Active).await?;
        let updated = user_body(ctx, &mut tx, user.id).await?;
        Ok::<_, ApiError>((user, updated))
    }
    .await;
    let (user, updated) = end_guarded(tx, outcome, state.lock_timeout).await?;
    let actor = actor_fields(standing.actor);
    tracing::info!(
        event = "team.user.reactivated",
        outcome = "success",
        organization_id = %ctx.organization_id,
        user_id = actor.user_id,
        api_key_id = actor.api_key_id,
        target_user_id = %user.id,
        trace_id,
        "security event"
    );
    Ok(Json(updated))
}
