//! Wire types and OpenAPI operations for the pipeline contract (ATS-004 §§7.2–7.4 and 7.11).
//! These operations are published for API consumers before their handlers are deployed.

use serde::{Deserialize, Deserializer, Serialize};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{AdditionalProperties, Schema};
use utoipa::{IntoParams, OpenApi, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;
use crate::routes::jobs::JobStatusName;
use crate::routes::patch::present;

/// An optional member that must be non-null when present.
fn non_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStageCategory {
    Active,
    Hired,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStageDefaultKey {
    Applied,
    Screening,
    Interview,
    Offer,
    Hired,
    Rejected,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum StageEntryAutomation {
    SendCandidateEmail {
        #[schema(value_type = String, format = "uuid")]
        id: Uuid,
        #[schema(min_length = 1, max_length = 200)]
        subject: String,
        #[schema(min_length = 1, max_length = 5000)]
        body: String,
    },
    NotifyUsers {
        #[schema(value_type = String, format = "uuid")]
        id: Uuid,
        #[schema(value_type = Vec<String>, format = "uuid", min_items = 1, max_items = 20)]
        user_ids: Vec<Uuid>,
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(nullable = false, max_length = 1000)]
        message: Option<String>,
    },
}

/// Omit the ID to let the server allocate it.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum StageEntryAutomationInput {
    SendCandidateEmail {
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(min_length = 1, max_length = 200)]
        subject: String,
        #[schema(min_length = 1, max_length = 5000)]
        body: String,
    },
    NotifyUsers {
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
        id: Option<Uuid>,
        #[schema(value_type = Vec<String>, format = "uuid", min_items = 1, max_items = 20)]
        user_ids: Vec<Uuid>,
        #[serde(
            default,
            deserialize_with = "non_null",
            skip_serializing_if = "Option::is_none"
        )]
        #[schema(nullable = false, max_length = 1000)]
        message: Option<String>,
    },
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineStage {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub job_id: Uuid,
    pub category: PipelineStageCategory,
    #[schema(required = true)]
    pub default_key: Option<PipelineStageDefaultKey>,
    #[schema(required = true)]
    pub name: Option<String>,
    pub position: String,
    #[serde(default)]
    #[schema(required = true, max_items = 5)]
    pub entry_automations: Vec<StageEntryAutomation>,
    pub has_scorecard_template: bool,
    #[schema(required = true, format = DateTime)]
    pub archived_at: Option<String>,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(format = DateTime)]
    pub updated_at: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct PipelineStages {
    pub items: Vec<PipelineStage>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListPipelineStages {
    #[param(default = false)]
    pub include_archived: Option<bool>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePipelineStage {
    #[schema(min_length = 1, max_length = 60)]
    pub name: String,
    /// Place the stage first when omitted or null.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub after_stage_id: Option<Uuid>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdatePipelineStage {
    /// Omit to keep the name. Null restores the translated name of a default stage.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>, min_length = 1, max_length = 60)]
    pub name: Option<Option<String>>,
    /// Omit to keep the position. Null moves the stage first.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub after_stage_id: Option<Option<Uuid>>,
    #[serde(
        default,
        deserialize_with = "non_null",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(nullable = false, max_items = 5)]
    pub entry_automations: Option<Vec<StageEntryAutomationInput>>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePipelineApplication {
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: Uuid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PipelineScorecardFilter {
    Pending,
    Complete,
    None,
}

#[derive(Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PipelineFilters {
    /// Search support starts with the board search feature.
    #[param(max_length = 100)]
    pub q: Option<String>,
    #[param(format = DateTime)]
    pub entered_after: Option<String>,
    #[param(format = DateTime)]
    pub entered_before: Option<String>,
    pub scorecards: Option<PipelineScorecardFilter>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GetPipelineBoard {
    #[param(minimum = 1, maximum = 100, default = 50)]
    pub limit_per_stage: Option<u8>,
    #[serde(flatten)]
    #[param(ignore)]
    pub filters: PipelineFilters,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListPipelineApplications {
    #[param(value_type = String, format = "uuid")]
    pub stage_id: Uuid,
    /// Opaque keyset cursor from the preceding page.
    pub cursor: Option<String>,
    #[param(minimum = 1, maximum = 100, default = 50)]
    pub limit: Option<u8>,
    #[serde(flatten)]
    #[param(ignore)]
    pub filters: PipelineFilters,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineCandidate {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(required = true)]
    pub full_name: Option<String>,
    #[schema(required = true)]
    pub email: Option<String>,
    pub anonymized: bool,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineScorecardCounts {
    pub requested: u16,
    pub submitted: u16,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineApplicationCard {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub job_id: Uuid,
    pub candidate: PipelineCandidate,
    #[schema(value_type = String, format = "uuid")]
    pub stage_id: Uuid,
    #[schema(format = DateTime)]
    pub stage_entered_at: String,
    #[schema(format = DateTime)]
    pub created_at: String,
    pub scorecards: PipelineScorecardCounts,
    pub unconfirmed: bool,
    pub confirmed_after_move: bool,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineApplicationPage {
    pub items: Vec<PipelineApplicationCard>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct CandidateApplications {
    pub items: Vec<PipelineApplicationCard>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineBoardColumn {
    pub stage: PipelineStage,
    pub application_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub matched_count: Option<u64>,
    #[serde(flatten)]
    pub page: PipelineApplicationPage,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineBoardJob {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub title: String,
    pub status: JobStatusName,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineBoard {
    pub job: PipelineBoardJob,
    pub stages: Vec<PipelineBoardColumn>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PipelinePrincipalKind {
    User,
    ApiKey,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelinePrincipal {
    pub kind: PipelinePrincipalKind,
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineTransition {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = Option<String>, format = "uuid", required = true)]
    pub from_stage_id: Option<Uuid>,
    #[schema(value_type = String, format = "uuid")]
    pub to_stage_id: Uuid,
    pub moved_by: PipelinePrincipal,
    #[schema(format = DateTime)]
    pub moved_at: String,
    #[schema(value_type = Option<String>, format = "uuid", required = true)]
    pub bulk_move_id: Option<Uuid>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct PipelineApplication {
    #[serde(flatten)]
    pub card: PipelineApplicationCard,
    /// Most recent transition first.
    pub history: Vec<PipelineTransition>,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MovePipelineApplication {
    #[schema(value_type = String, format = "uuid")]
    pub from_stage_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub to_stage_id: Uuid,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BulkStageMoveItem {
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub from_stage_id: Uuid,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MovePipelineApplications {
    #[schema(value_type = String, format = "uuid")]
    pub to_stage_id: Uuid,
    #[schema(min_items = 1, max_items = 100)]
    pub items: Vec<BulkStageMoveItem>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
pub struct BulkStageMove {
    #[schema(value_type = String, format = "uuid")]
    pub bulk_move_id: Uuid,
    pub items: Vec<PipelineApplication>,
}

/// An application intake can return a duplicate application, job state, or pipeline conflict.
#[derive(Serialize, ToSchema)]
pub struct PipelineIntakeConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// The existing application ID, present for application-exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub application_id: Option<Uuid>,
}

/// An application move can return a stage or pipeline conflict.
#[derive(Serialize, ToSchema)]
pub struct PipelineMoveConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// Present for a stage conflict.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub current_stage_id: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub struct StalePipelineApplication {
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub current_stage_id: Uuid,
}

/// A bulk move can return a stage or pipeline conflict.
#[derive(Serialize, ToSchema)]
pub struct BulkPipelineMoveConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// Present for a stage conflict, with an entry for each stale application.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, min_items = 1, max_items = 100)]
    pub items: Option<Vec<StalePipelineApplication>>,
}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages", tag = "pipeline",
    operation_id = "listPipelineStages",
    description = "Pipeline contract preview. Requires jobs.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ListPipelineStages),
    responses(
        (status = 200, description = "Success.", body = PipelineStages),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration; production handlers are registered separately.
fn list_pipeline_stages() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages", tag = "pipeline",
    operation_id = "createPipelineStage",
    description = "Pipeline contract preview. Requires jobs.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    request_body = CreatePipelineStage,
    responses(
        (status = 201, description = "Created.", body = PipelineStage),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "pipeline-conflict or job-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid name or placement.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration; production handlers are registered separately.
fn create_pipeline_stage() {}

#[utoipa::path(
    patch, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}", tag = "pipeline",
    operation_id = "updatePipelineStage",
    description = "Pipeline contract preview. Requires jobs.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ("stage_id" = String, Path, format = "uuid")),
    request_body = UpdatePipelineStage,
    responses(
        (status = 200, description = "Success.", body = PipelineStage),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "pipeline-conflict or job-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid name, placement, or automation.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration; production handlers are registered separately.
fn update_pipeline_stage() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/stages/{stage_id}/archive", tag = "pipeline",
    operation_id = "archivePipelineStage",
    description = "Pipeline contract preview. Requires jobs.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ("stage_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = PipelineStage),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "pipeline-conflict or job-state-conflict.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration; production handlers are registered separately.
fn archive_pipeline_stage() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline", tag = "pipeline",
    operation_id = "getPipelineBoard",
    description = "Pipeline contract preview. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), GetPipelineBoard, PipelineFilters),
    responses(
        (status = 200, description = "Success.", body = PipelineBoard),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "pipeline-not-ready.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid limit or filters, search.too_short, or search.unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration; production handlers are registered separately.
fn get_pipeline_board() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications", tag = "pipeline",
    operation_id = "listPipelineApplications",
    description = "Pipeline contract preview. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid"), ListPipelineApplications, PipelineFilters),
    responses(
        (status = 200, description = "Success.", body = PipelineApplicationPage),
        (status = 400, description = "Malformed cursor.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid limit or filters, search.too_short, or search.unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration; production handlers are registered separately.
fn list_pipeline_applications() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications", tag = "pipeline",
    operation_id = "createPipelineApplication",
    description = "Pipeline contract preview. Requires applications.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    request_body = CreatePipelineApplication,
    responses(
        (status = 201, description = "Created.", body = PipelineApplication),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "application-exists with the existing application_id, job-state-conflict, or pipeline-not-ready.", body = PipelineIntakeConflict, content_type = "application/problem+json"),
        (status = 410, description = "candidate-anonymized.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Invalid input.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration; production handlers are registered separately.
fn create_pipeline_application() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/applications/{application_id}", tag = "pipeline",
    operation_id = "getPipelineApplication",
    description = "Pipeline contract preview. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = PipelineApplication),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration; production handlers are registered separately.
fn get_pipeline_application() {}

#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/candidates/{candidate_id}/applications", tag = "pipeline",
    operation_id = "listCandidateApplications",
    description = "Pipeline contract preview. Requires applications.read.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("candidate_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "Success.", body = CandidateApplications),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration; production handlers are registered separately.
fn list_candidate_applications() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/applications/{application_id}/move-stage", tag = "pipeline",
    operation_id = "movePipelineApplication",
    description = "Pipeline contract preview. Requires applications.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("application_id" = String, Path, format = "uuid")),
    request_body = MovePipelineApplication,
    responses(
        (status = 200, description = "Success.", body = PipelineApplication),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "stage-conflict with current_stage_id, or pipeline-conflict.", body = PipelineMoveConflict, content_type = "application/problem+json"),
        (status = 422, description = "The target belongs to a different job or equals the source stage.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration; production handlers are registered separately.
fn move_pipeline_application() {}

#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/applications/move-stage", tag = "pipeline",
    operation_id = "movePipelineApplications",
    description = "Pipeline contract preview. Requires applications.manage.",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    request_body = MovePipelineApplications,
    responses(
        (status = 200, description = "Success.", body = BulkStageMove),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "The resource is outside the caller's scope or does not exist.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "stage-conflict with each stale application_id and current_stage_id, or pipeline-conflict.", body = BulkPipelineMoveConflict, content_type = "application/problem+json"),
        (status = 422, description = "Invalid or duplicate items, or a target or application from another job.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
#[allow(dead_code)] // OpenAPI declaration; production handlers are registered separately.
fn move_pipeline_applications() {}

#[derive(OpenApi)]
#[openapi(
    paths(
        list_pipeline_stages,
        create_pipeline_stage,
        update_pipeline_stage,
        archive_pipeline_stage,
        get_pipeline_board,
        list_pipeline_applications,
        create_pipeline_application,
        get_pipeline_application,
        list_candidate_applications,
        move_pipeline_application,
        move_pipeline_applications,
    ),
    components(schemas(PipelineScorecardFilter)),
    tags((name = "pipeline", description = "Pipeline contract preview.")),
)]
struct PipelineContract;

pub(crate) fn document() -> utoipa::openapi::OpenApi {
    let mut document = PipelineContract::openapi();
    // Utoipa does not carry deny_unknown_fields over to internally tagged enum branches.
    let schemas = &mut document
        .components
        .as_mut()
        .expect("pipeline schemas")
        .schemas;
    let input = schemas
        .get_mut(StageEntryAutomationInput::name().as_ref())
        .expect("stage entry automation input schema");
    let RefOr::T(Schema::OneOf(variants)) = input else {
        unreachable!("stage entry automation inputs have a oneOf schema");
    };
    for variant in &mut variants.items {
        let RefOr::T(Schema::Object(object)) = variant else {
            unreachable!("each stage entry automation input is an inline object");
        };
        object.additional_properties = Some(Box::new(AdditionalProperties::FreeForm(false)));
    }

    for path in document.paths.paths.values_mut() {
        for operation in [&mut path.get, &mut path.post, &mut path.patch]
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
    document
}
