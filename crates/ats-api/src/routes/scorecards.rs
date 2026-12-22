//! Scorecard templates, panels, and blinded staff evaluations.

use ats_core::auth::permissions::UnitPermission;
use ats_core::extensions::pii::PiiField;
use ats_core::ids::{ApplicationId, PipelineStageId, UserId};
use ats_core::jobs::drafts::AttributeInput;
use ats_core::scorecards::{
    self, ApplicationScorecards, PanelChange, PanelMember, Rating, Recommendation,
    ScorecardCandidate, ScorecardError, ScorecardRequestPage, Status, Submission,
    templates::Template,
};
use axum::extract::{Path, Query, State, rejection::QueryRejection};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::BusinessUnitScope;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::jobs::{ScorecardAttributeRequest, created_by, job_id};
use crate::routes::team::{database_error, path_id};
use ats_core::privacy::audit::TraceId;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StageTemplateInput {
    #[schema(min_items = 1, max_items = 20)]
    pub attributes: Vec<ScorecardAttributeRequest>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PanelInput {
    #[schema(value_type = Vec<String>, max_items = 10)]
    pub user_ids: Vec<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct PanelResponse {
    pub panel: Vec<PanelMember>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SubmissionInput {
    pub ratings: Vec<Rating>,
    pub recommendation: Recommendation,
    #[serde(default)]
    #[schema(max_length = 10000)]
    pub notes: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ScorecardRequestsQuery {
    pub status: Option<Status>,
    pub cursor: Option<String>,
    #[serde(default = "default_limit")]
    #[param(minimum = 1, maximum = 100)]
    pub limit: i64,
}

fn default_limit() -> i64 {
    50
}

fn scorecard_error(error: ScorecardError, state: &AppState) -> ApiError {
    match error {
        ScorecardError::Database(error) => database_error(error, state.lock_timeout),
        ScorecardError::NotFound => ApiError::NotFound,
        ScorecardError::Forbidden => ApiError::Forbidden,
        ScorecardError::NotPanelist => ApiError::NotAPanelist,
        ScorecardError::AlreadySubmitted => ApiError::ScorecardAlreadySubmitted,
        ScorecardError::Anonymized => ApiError::CandidateAnonymized,
        ScorecardError::Conflict(detail) => ApiError::PipelineConflict { detail },
        ScorecardError::JobState(status) => ApiError::JobTransitionConflict { status },
        ScorecardError::MalformedCursor => ApiError::MalformedRequest,
        ScorecardError::Invalid(issues) => ApiError::Validation(
            issues
                .into_iter()
                .map(|issue| FieldError::with_code(issue.pointer, issue.code, issue.message))
                .collect(),
        ),
    }
}

fn mask_candidate(state: &AppState, scope: &BusinessUnitScope, candidate: &mut ScorecardCandidate) {
    if let Some(name) = candidate.full_name.take() {
        candidate.full_name = state
            .extensions
            .pii_masker
            .mask(
                scope.ctx.viewer(),
                scope.business_unit.id,
                PiiField::FullName,
                &name,
            )
            .into_option();
    }
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template",
    tag = "pipeline", operation_id = "getScorecardTemplate",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ("stage_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The stage's current scorecard template.", body = Template),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires jobs.read.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The job or stage is outside the scope, or has no template.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_template(
    scope: BusinessUnitScope,
    Path((_, job, stage)): Path<(String, String, String)>,
) -> Result<Json<Template>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::JobsRead)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let template = scorecards::templates::get(
        &mut tx,
        unit,
        job_id(&job)?,
        PipelineStageId::from_uuid(path_id(&stage)?),
    )
    .await?
    .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(Json(template))
}

#[utoipa::path(
    put, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/scorecard-template",
    tag = "pipeline", operation_id = "putScorecardTemplate",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ("stage_id" = String, Path, format = "uuid")),
    request_body = StageTemplateInput,
    responses(
        (status = 200, description = "The saved template.", body = Template),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires jobs.manage.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The job or stage is outside the scope.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "The job is closed or filled.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid attributes.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A required lock was unavailable; retry.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn put_template(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, job, stage)): Path<(String, String, String)>,
    ApiJson(input): ApiJson<StageTemplateInput>,
) -> Result<Json<Template>, ApiError> {
    let unit = scope.business_unit.id;
    scope.ctx.require_in(unit, UnitPermission::JobsManage)?;
    let attributes = input
        .attributes
        .into_iter()
        .map(|attribute| AttributeInput {
            id: attribute.id,
            name: attribute.name,
            description: attribute.description,
            criterion_id: attribute.criterion_id,
        })
        .collect();
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let template = scorecards::templates::put(
        &mut tx,
        unit,
        job_id(&job)?,
        PipelineStageId::from_uuid(path_id(&stage)?),
        attributes,
        state.clock.now(),
    )
    .await
    .map_err(|error| scorecard_error(error, &state))?;
    tx.commit().await?;
    Ok(Json(template))
}

#[utoipa::path(
    put, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/panel",
    tag = "pipeline", operation_id = "setScorecardPanel",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid"), ("stage_id" = String, Path, format = "uuid")),
    request_body = PanelInput,
    responses(
        (status = 200, description = "The panel with status only.", body = PanelResponse),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires applications.manage.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The application or stage is outside the scope.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "No template, or a new panelist could already read a submitted scorecard.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "The candidate was anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid panel.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A required lock was unavailable; retry.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn set_panel(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    request_id: Option<Extension<RequestId>>,
    Path((_, application, stage)): Path<(String, String, String)>,
    ApiJson(input): ApiJson<PanelInput>,
) -> Result<Json<PanelResponse>, ApiError> {
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::ApplicationsManage)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let panel = scorecards::panel::set(
        &mut tx,
        unit,
        PanelChange {
            application: ApplicationId::from_uuid(path_id(&application)?),
            stage: PipelineStageId::from_uuid(path_id(&stage)?),
            user_ids: input.user_ids.into_iter().map(UserId::from_uuid).collect(),
            requested_by: created_by(&scope.ctx),
            at: state.clock.now(),
            trace_id: TraceId::parse(trace_id(&request_id)),
        },
    )
    .await
    .map_err(|error| scorecard_error(error, &state))?;
    tx.commit().await?;
    state.live.notify_poll();
    Ok(Json(PanelResponse { panel }))
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/scorecards",
    tag = "pipeline", operation_id = "getApplicationScorecards",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Scorecards visible to the authenticated staff member under blind review.", body = ApplicationScorecards),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "No scorecard read permission, or an API key.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The application is outside the scope or the interviewer is on no panel.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A required lock was unavailable; retry.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_scorecards(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, application)): Path<(String, String)>,
) -> Result<Json<ApplicationScorecards>, ApiError> {
    let principal = scope.ctx.staff_principal().ok_or(ApiError::Forbidden)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let mut result = scorecards::view(
        &mut tx,
        scope.business_unit.id,
        principal,
        ApplicationId::from_uuid(path_id(&application)?),
    )
    .await
    .map_err(|error| scorecard_error(error, &state))?;
    mask_candidate(&state, &scope, &mut result.candidate);
    tx.commit().await?;
    Ok(Json(result))
}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard",
    tag = "pipeline", operation_id = "submitScorecard",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid"), ("stage_id" = String, Path, format = "uuid")),
    request_body = SubmissionInput,
    responses(
        (status = 201, description = "The saved final scorecard and the unlocked stage.", body = ApplicationScorecards),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires a staff panelist with interviews.feedback.write.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The application is outside the scope.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "A scorecard was already submitted.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "The candidate was anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid ratings or notes.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "A required lock was unavailable; retry.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn submit_scorecard(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    request_id: Option<Extension<RequestId>>,
    Path((_, application, stage)): Path<(String, String, String)>,
    ApiJson(input): ApiJson<SubmissionInput>,
) -> Result<(StatusCode, Json<ApplicationScorecards>), ApiError> {
    let principal = scope.ctx.staff_principal().ok_or(ApiError::Forbidden)?;
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::InterviewsFeedbackWrite)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let mut result = scorecards::submission::submit(
        &mut tx,
        unit,
        principal,
        Submission {
            application: ApplicationId::from_uuid(path_id(&application)?),
            stage: PipelineStageId::from_uuid(path_id(&stage)?),
            ratings: input.ratings,
            recommendation: input.recommendation,
            notes: input.notes,
            at: state.clock.now(),
            trace_id: TraceId::parse(trace_id(&request_id)),
        },
    )
    .await
    .map_err(|error| scorecard_error(error, &state))?;
    mask_candidate(&state, &scope, &mut result.candidate);
    tx.commit().await?;
    state.live.notify_poll();
    Ok((StatusCode::CREATED, Json(result)))
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/scorecard-requests",
    tag = "pipeline", operation_id = "listScorecardRequests",
    params(("business_unit_id" = String, Path, format = "uuid"), ScorecardRequestsQuery),
    responses(
        (status = 200, description = "The authenticated staff member's own scorecard requests.", body = ScorecardRequestPage),
        (status = 400, description = "Invalid cursor or query.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Requires a staff session with interviews.feedback.write.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The business unit is outside the scope.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid page limit.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_scorecard_requests(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    query: Result<Query<ScorecardRequestsQuery>, QueryRejection>,
) -> Result<Json<ScorecardRequestPage>, ApiError> {
    let principal = scope.ctx.staff_principal().ok_or(ApiError::Forbidden)?;
    let unit = scope.business_unit.id;
    scope
        .ctx
        .require_in(unit, UnitPermission::InterviewsFeedbackWrite)?;
    let Query(query) = query.map_err(|_| ApiError::MalformedRequest)?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let mut page = scorecards::list_requests(
        &mut tx,
        unit,
        principal,
        query.status,
        query.cursor.as_deref(),
        query.limit,
    )
    .await
    .map_err(|error| scorecard_error(error, &state))?;
    for item in &mut page.items {
        mask_candidate(&state, &scope, &mut item.candidate);
    }
    tx.commit().await?;
    Ok(Json(page))
}
