//! Scheduling preferences and interviewer pools (interview scheduling spec §7.3).
//!
//! Preferences belong to a signed-in person: an API key gets `403`. Pools belong to a business
//! unit.

use ats_core::auth::permissions::UnitPermission;
use ats_core::ids::{InterviewerPoolId, UserId};
use ats_core::privacy::audit::TraceId;
use ats_core::repo;
use ats_core::scheduling::pools::{self, NewPool, Pool, PoolChanges, PoolError, Writer};
use ats_core::scheduling::preferences::{
    self, DEFAULT_BUFFER_MINUTES, DEFAULT_DAILY_CAP, Preferences, PreferencesInput, WeeklyHours,
};
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::team::path_id;

/// Your scheduling preferences. `time_zone`, `weekly_hours`, and `updated_at` are null until you
/// save them; the two numbers then hold the defaults.
#[derive(Serialize, ToSchema)]
pub struct SchedulingPreferences {
    #[schema(required = true)]
    pub time_zone: Option<String>,
    #[schema(required = true)]
    pub weekly_hours: Option<WeeklyHours>,
    pub buffer_minutes: i16,
    pub daily_cap: i16,
    #[schema(required = true, format = DateTime)]
    pub updated_at: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PutSchedulingPreferences {
    /// An IANA time zone name, never an offset.
    pub time_zone: String,
    pub weekly_hours: WeeklyHours,
    /// 0 to 120 in steps of 5. Default 15.
    pub buffer_minutes: Option<i64>,
    /// 1 to 20. Default 3.
    pub daily_cap: Option<i64>,
}

#[derive(Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PoolAllocation {
    RoundRobin,
    LeastBusy,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InterviewerEligibility {
    Eligible,
    NotConnected,
    NeedsReconnect,
    NoPreferences,
    NoAccess,
}

#[derive(Serialize, ToSchema)]
pub struct PoolMemberUser {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub display_name: String,
}

#[derive(Serialize, ToSchema)]
pub struct PoolMember {
    pub user: PoolMemberUser,
    /// From 0: the round robin's rotation order.
    pub position: u32,
    pub eligibility: InterviewerEligibility,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PoolCreatorKind {
    User,
    ApiKey,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct PoolCreator {
    pub kind: PoolCreatorKind,
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
}

#[derive(Serialize, ToSchema)]
pub struct InterviewerPool {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    pub allocation: PoolAllocation,
    pub members: Vec<PoolMember>,
    #[schema(required = true, format = DateTime)]
    pub archived_at: Option<String>,
    pub created_by: PoolCreator,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(format = DateTime)]
    pub updated_at: String,
}

#[derive(Serialize, ToSchema)]
pub struct InterviewerPoolList {
    pub items: Vec<InterviewerPool>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateInterviewerPool {
    /// 1 to 80 characters, unique among the unit's pools that are not archived.
    pub name: String,
    pub allocation: PoolAllocation,
    /// 1 to 20 users who may write interview feedback in the unit, in rotation order.
    #[schema(value_type = Vec<String>)]
    pub member_user_ids: Vec<Uuid>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateInterviewerPool {
    pub name: Option<String>,
    pub allocation: Option<PoolAllocation>,
    /// Replaces the members.
    #[schema(value_type = Option<Vec<String>>)]
    pub member_user_ids: Option<Vec<Uuid>>,
}

#[derive(Deserialize)]
pub struct PoolListQuery {
    include_archived: Option<bool>,
}

fn person(ctx: &AuthContext) -> Result<UserId, ApiError> {
    ctx.require_user_session()?;
    ctx.user_id().ok_or(ApiError::Forbidden)
}

fn preferences_body(stored: Option<Preferences>) -> SchedulingPreferences {
    match stored {
        Some(stored) => SchedulingPreferences {
            time_zone: Some(stored.values.time_zone),
            weekly_hours: Some(stored.values.weekly_hours),
            buffer_minutes: stored.values.buffer_minutes,
            daily_cap: stored.values.daily_cap,
            updated_at: Some(stored.updated_at.to_string()),
        },
        None => SchedulingPreferences {
            time_zone: None,
            weekly_hours: None,
            buffer_minutes: DEFAULT_BUFFER_MINUTES,
            daily_cap: DEFAULT_DAILY_CAP,
            updated_at: None,
        },
    }
}

/// Your scheduling preferences.
///
/// Requires a user session.
#[utoipa::path(
    get, path = "/v1/me/scheduling-preferences", tag = "scheduling",
    operation_id = "getMySchedulingPreferences",
    responses(
        (status = 200, description = "Your preferences, or the defaults.", body = SchedulingPreferences),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller is an API key.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_my_scheduling_preferences(
    ctx: AuthContext,
) -> Result<Json<SchedulingPreferences>, ApiError> {
    let user = person(&ctx)?;
    let mut tx = ctx.tenant_tx().await?;
    let stored = repo::scheduling::get_preferences(&mut tx, user).await?;
    tx.commit().await?;
    Ok(Json(preferences_body(stored)))
}

/// Save your scheduling preferences.
///
/// Requires a user session.
#[utoipa::path(
    put, path = "/v1/me/scheduling-preferences", tag = "scheduling",
    operation_id = "putMySchedulingPreferences",
    request_body = PutSchedulingPreferences,
    responses(
        (status = 200, description = "Saved.", body = SchedulingPreferences),
        (status = 401, description = "Unauthenticated: no live user session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller is an API key; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `scheduling.time_zone_unknown`, `scheduling.hours_invalid`, `scheduling.buffer_invalid`, `scheduling.daily_cap_invalid`; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn put_my_scheduling_preferences(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    ApiJson(request): ApiJson<PutSchedulingPreferences>,
) -> Result<Json<SchedulingPreferences>, ApiError> {
    let user = person(&ctx)?;
    let values = preferences::validate(PreferencesInput {
        time_zone: request.time_zone,
        weekly_hours: request.weekly_hours,
        buffer_minutes: request.buffer_minutes,
        daily_cap: request.daily_cap,
    })
    .map_err(|violations| {
        ApiError::Validation(
            violations
                .into_iter()
                .map(|v| FieldError::with_code(v.pointer, v.code, v.message))
                .collect(),
        )
    })?;
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    let trace = TraceId::parse(trace_id(&request_id));
    let saved = preferences::save(&mut tx, user, values, trace, state.clock.now()).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(preferences_body(Some(saved))))
}

fn invalid(pointer: impl Into<String>, code: &str, message: &str) -> ApiError {
    ApiError::Validation(vec![FieldError::with_code(pointer, code, message)])
}

fn pool_error(error: PoolError) -> ApiError {
    let message = error.to_string();
    match error {
        PoolError::NotFound => ApiError::NotFound,
        PoolError::NameInvalid => invalid("/name", "pool.name_invalid", &message),
        PoolError::NameTaken => invalid("/name", "pool.name_taken", &message),
        PoolError::MemberCount => invalid("/member_user_ids", "pool.member_count", &message),
        PoolError::MemberDuplicate => {
            invalid("/member_user_ids", "pool.member_duplicate", &message)
        }
        PoolError::MemberWithoutAccess(refused) => ApiError::Validation(
            refused
                .into_iter()
                .map(|index| {
                    FieldError::with_code(
                        format!("/member_user_ids/{index}"),
                        "pool.member_without_access",
                        message.clone(),
                    )
                })
                .collect(),
        ),
        PoolError::Db(error) => error.into(),
    }
}

fn allocation(value: PoolAllocation) -> pools::Allocation {
    match value {
        PoolAllocation::RoundRobin => pools::Allocation::RoundRobin,
        PoolAllocation::LeastBusy => pools::Allocation::LeastBusy,
    }
}

fn users(ids: Vec<Uuid>) -> Vec<UserId> {
    ids.into_iter().map(UserId::from_uuid).collect()
}

fn pool_body(pool: Pool) -> Result<InterviewerPool, ApiError> {
    let record = pool.record;
    Ok(InterviewerPool {
        id: record.id.as_uuid(),
        name: record.name,
        allocation: match record.allocation {
            pools::Allocation::RoundRobin => PoolAllocation::RoundRobin,
            pools::Allocation::LeastBusy => PoolAllocation::LeastBusy,
        },
        members: (0..)
            .zip(pool.members)
            .map(|(position, member)| PoolMember {
                eligibility: match member.eligibility() {
                    pools::Eligibility::Eligible => InterviewerEligibility::Eligible,
                    pools::Eligibility::NotConnected => InterviewerEligibility::NotConnected,
                    pools::Eligibility::NeedsReconnect => InterviewerEligibility::NeedsReconnect,
                    pools::Eligibility::NoPreferences => InterviewerEligibility::NoPreferences,
                    pools::Eligibility::NoAccess => InterviewerEligibility::NoAccess,
                },
                user: PoolMemberUser {
                    id: member.user_id.as_uuid(),
                    display_name: member.display_name,
                },
                position,
            })
            .collect(),
        archived_at: record.archived_at.map(|at| at.to_string()),
        created_by: serde_json::from_value(record.created_by)
            .map_err(|_| ApiError::internal("a stored pool creator is malformed"))?,
        created_at: record.created_at.to_string(),
        updated_at: record.updated_at.to_string(),
    })
}

fn pool_id(raw: &str) -> Result<InterviewerPoolId, ApiError> {
    path_id(raw).map(InterviewerPoolId::from_uuid)
}

fn writer(
    state: &AppState,
    ctx: &AuthContext,
    request_id: &Option<Extension<RequestId>>,
) -> Writer {
    Writer {
        actor: ctx.actor(),
        trace_id: TraceId::parse(trace_id(request_id)),
        now: state.clock.now(),
    }
}

/// The interviewer pools of a business unit, by name.
///
/// Requires `scheduling.read`.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/interviewer-pools", tag = "scheduling",
    operation_id = "listInterviewerPools",
    params(
        ("business_unit_id" = String, Path, format = "uuid"),
        ("include_archived" = Option<bool>, Query, description = "Also archived pools."),
    ),
    responses(
        (status = 200, description = "The pools.", body = InterviewerPoolList),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_interviewer_pools(
    scope: BusinessUnitScope,
    query: Result<Query<PoolListQuery>, QueryRejection>,
) -> Result<Json<InterviewerPoolList>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::SchedulingRead)?;
    let Query(query) = query.map_err(|_| ApiError::MalformedRequest)?;
    let mut tx = scope.ctx.tenant_tx().await?;
    let found = pools::list(&mut tx, unit, query.include_archived == Some(true)).await?;
    tx.commit().await?;
    let items = found.into_iter().map(pool_body).collect::<Result<_, _>>()?;
    Ok(Json(InterviewerPoolList { items }))
}

/// Create an interviewer pool.
///
/// Requires `scheduling.manage`.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/interviewer-pools", tag = "scheduling",
    operation_id = "createInterviewerPool",
    params(("business_unit_id" = String, Path, format = "uuid")),
    request_body = CreateInterviewerPool,
    responses(
        (status = 201, description = "Created.", body = InterviewerPool),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `pool.name_invalid`, `pool.name_taken`, `pool.member_count`, `pool.member_duplicate`, `pool.member_without_access`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn create_interviewer_pool(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    ApiJson(request): ApiJson<CreateInterviewerPool>,
) -> Result<(StatusCode, Json<InterviewerPool>), ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::SchedulingManage)?;
    let writer = writer(&state, &scope.ctx, &request_id);
    let new = NewPool {
        name: request.name,
        allocation: allocation(request.allocation),
        member_user_ids: users(request.member_user_ids),
    };
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let pool = pools::create(&mut tx, unit, new, &writer)
        .await
        .map_err(pool_error)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok((StatusCode::CREATED, Json(pool_body(pool)?)))
}

/// One interviewer pool.
///
/// Requires `scheduling.read`.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}", tag = "scheduling",
    operation_id = "getInterviewerPool",
    params(("business_unit_id" = String, Path, format = "uuid"), ("pool_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The pool.", body = InterviewerPool),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_interviewer_pool(
    scope: BusinessUnitScope,
    Path((_, raw_pool)): Path<(String, String)>,
) -> Result<Json<InterviewerPool>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::SchedulingRead)?;
    let id = pool_id(&raw_pool)?;
    let mut tx = scope.ctx.tenant_tx().await?;
    let pool = pools::get(&mut tx, unit, id).await.map_err(pool_error)?;
    tx.commit().await?;
    Ok(Json(pool_body(pool)?))
}

/// Change an interviewer pool.
///
/// Requires `scheduling.manage`.
#[utoipa::path(
    patch, path = "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}", tag = "scheduling",
    operation_id = "updateInterviewerPool",
    params(("business_unit_id" = String, Path, format = "uuid"), ("pool_id" = String, Path, format = "uuid")),
    request_body = UpdateInterviewerPool,
    responses(
        (status = 200, description = "The pool as it is now.", body = InterviewerPool),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes as for a create.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn update_interviewer_pool(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_pool)): Path<(String, String)>,
    ApiJson(request): ApiJson<UpdateInterviewerPool>,
) -> Result<Json<InterviewerPool>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::SchedulingManage)?;
    let id = pool_id(&raw_pool)?;
    let writer = writer(&state, &scope.ctx, &request_id);
    let changes = PoolChanges {
        name: request.name,
        allocation: request.allocation.map(allocation),
        member_user_ids: request.member_user_ids.map(users),
    };
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let pool = pools::update(&mut tx, unit, id, changes, &writer)
        .await
        .map_err(pool_error)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(pool_body(pool)?))
}

/// Archive an interviewer pool.
///
/// Requires `scheduling.manage`. Archiving an archived pool changes nothing.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/interviewer-pools/{pool_id}/archive", tag = "scheduling",
    operation_id = "archiveInterviewerPool",
    params(("business_unit_id" = String, Path, format = "uuid"), ("pool_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The archived pool.", body = InterviewerPool),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A database lock wait timed out. Retry the request.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
)]
pub async fn archive_interviewer_pool(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_pool)): Path<(String, String)>,
) -> Result<Json<InterviewerPool>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::SchedulingManage)?;
    let id = pool_id(&raw_pool)?;
    let writer = writer(&state, &scope.ctx, &request_id);
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let pool = pools::archive(&mut tx, unit, id, &writer)
        .await
        .map_err(pool_error)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(pool_body(pool)?))
}
