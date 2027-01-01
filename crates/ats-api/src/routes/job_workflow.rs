//! The approval gate and the openings operations (job requisitions spec §7.4, §7.5): submit,
//! withdraw, approve, reject, unpublish, and close a job, fill, cancel, and reopen its openings,
//! and read its approvals. Every status change goes through `ats_core::jobs::workflow` and
//! `ats_core::jobs::openings` (ADR 0005 §1); a handler checks the caller's permission, calls one
//! function, and writes the response.
//!
//! A job addressed by its ID is looked up in the unit first (`404` when it is not there, also for
//! a job of another unit or organization), then the permission is checked (`403`), so another
//! organization's job is indistinguishable from one that does not exist. An API key never holds
//! `jobs.approve`, so it gets `403` on `approve` and `reject`.
//!
//! The approver's comment is staff free text: it never appears in logs, Problem Details, or
//! `audit_logs` details (spec §4).

use std::fmt;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::UnitPermission;
use ats_core::extensions::pii::PiiField;
use ats_core::ids::{JobApprovalId, JobId, JobOpeningId};
use ats_core::jobs::indexing::Indexing;
use ats_core::jobs::workflow::{self, Approver, Context, Transition, WorkflowError};
use ats_core::jobs::{JobStatus, openings};
use ats_core::privacy::audit::TraceId;
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::repo::job_workflow::JobApproval;
use ats_core::tenancy::TenantTx;
use axum::extract::{Path, State};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{BusinessUnitScope, Principal};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::fit;
use crate::routes::jobs::{
    ApprovalDecisionName, CreatedByBody, JobBody, SalaryPeriodName, body, created_by_body, job_id,
    require_manage, reveal_ideal_profiles,
};
use crate::routes::masking::PersonMasker;
use crate::routes::team::database_error;

/// Withdraw the submission the caller saw.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct WithdrawRequest {
    /// The pending approval, as `pending_approval.id` of the job names it.
    #[schema(value_type = String, format = "uuid")]
    pub approval_id: Uuid,
}

impl<'de> Deserialize<'de> for WithdrawRequest {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;

        impl<'de> serde::de::Visitor<'de> for Object {
            type Value = WithdrawRequest;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object with an approval ID")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<Self::Value, M::Error> {
                WithdrawRequest::deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }

        deserializer.deserialize_map(Object)
    }
}

/// The decision on a pending submission.
// `Debug` leaves the comment out (spec §4).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveRequest {
    /// The pending approval, as `pending_approval.id` of the job names it.
    #[schema(value_type = String, format = "uuid")]
    pub approval_id: Uuid,
    /// The approver's reason, at most 1,000 characters.
    #[serde(default)]
    pub comment: Option<String>,
}

impl fmt::Debug for ApproveRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApproveRequest")
            .field("approval_id", &self.approval_id)
            .finish_non_exhaustive()
    }
}

/// The rejection of a pending submission.
// `Debug` leaves the comment out (spec §4).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RejectRequest {
    /// The pending approval, as `pending_approval.id` of the job names it.
    #[schema(value_type = String, format = "uuid")]
    pub approval_id: Uuid,
    /// Why the job is rejected: 1 to 1,000 characters, visible in the approvals list.
    pub comment: String,
}

impl fmt::Debug for RejectRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RejectRequest")
            .field("approval_id", &self.approval_id)
            .finish_non_exhaustive()
    }
}

/// The pay that was submitted for approval.
#[derive(Debug, Serialize, ToSchema)]
pub struct ApprovalSalaryBody {
    pub min_cents: i64,
    pub max_cents: i64,
    /// ISO 4217, such as `BRL`.
    pub currency: String,
    pub period: SalaryPeriodName,
}

/// One submission of a job for approval, and how it ended.
// `Debug` leaves the comment out (spec §4).
#[derive(Serialize, ToSchema)]
pub struct ApprovalBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub submitted_by: CreatedByBody,
    /// The name of the user or API key that submitted. A user's name passes the unit's PII
    /// masking; `null` when it is masked or not found.
    #[schema(required)]
    pub submitted_by_name: Option<String>,
    #[schema(format = "date-time")]
    pub submitted_at: String,
    /// The openings that were not cancelled at submission.
    pub headcount: u32,
    pub salary: Option<ApprovalSalaryBody>,
    /// The guardrail rule set version at submission.
    pub rules_version: String,
    /// The `warn` findings the approver saw.
    pub warning_rule_ids: Vec<String>,
    /// `null` while the approval is pending.
    pub decision: Option<ApprovalDecisionName>,
    /// A `withdrawn` decision may name an API key; an approval or rejection names a user.
    pub decided_by: Option<CreatedByBody>,
    /// The name of the user or API key that decided, masked as `submitted_by_name` is; `null`
    /// while the approval is pending, and when it is masked or not found.
    #[schema(required)]
    pub decided_by_name: Option<String>,
    #[schema(format = "date-time")]
    pub decided_at: Option<String>,
    /// The approver's reason; required to reject.
    pub comment: Option<String>,
    /// An organization owner approved their own submission.
    pub self_approved: bool,
}

impl fmt::Debug for ApprovalBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApprovalBody")
            .field("id", &self.id)
            .field("decision", &self.decision)
            .finish_non_exhaustive()
    }
}

/// A job's approvals.
#[derive(Debug, Serialize, ToSchema)]
pub struct ApprovalList {
    /// Newest first.
    pub items: Vec<ApprovalBody>,
}

fn approval_body(approval: JobApproval, names: &[(CreatedBy, String)]) -> ApprovalBody {
    let name_of = |principal: CreatedBy| {
        names
            .iter()
            .find(|(of, _)| *of == principal)
            .map(|(_, name)| name.clone())
    };
    ApprovalBody {
        submitted_by_name: name_of(approval.submitted_by),
        decided_by_name: approval.decided_by.and_then(name_of),
        id: approval.id.as_uuid(),
        submitted_by: created_by_body(approval.submitted_by),
        submitted_at: approval.submitted_at.to_string(),
        headcount: approval.headcount,
        salary: match (
            approval.salary_min_cents,
            approval.salary_max_cents,
            approval.salary_period,
        ) {
            (Some(min), Some(max), Some(period)) => Some(ApprovalSalaryBody {
                min_cents: min,
                max_cents: max,
                currency: approval.currency,
                period: period.into(),
            }),
            _ => None,
        },
        rules_version: approval.rules_version,
        warning_rule_ids: approval.warning_rule_ids,
        decision: approval.decision.map(Into::into),
        decided_by: approval.decided_by.map(created_by_body),
        decided_at: approval.decided_at.map(|at| at.to_string()),
        comment: approval.comment,
        self_approved: approval.self_approved,
    }
}

/// A path ID that is not a UUID names no opening: `404`.
fn opening_id(raw: &str) -> Result<JobOpeningId, ApiError> {
    Uuid::parse_str(raw)
        .map(JobOpeningId::from_uuid)
        .map_err(|_| ApiError::NotFound)
}

/// `indexing` is [`AppState::indexing`], taken before the transaction the context serves.
pub(crate) fn context(
    state: &AppState,
    indexing: &Indexing,
    request_id: &Option<Extension<RequestId>>,
    scope: &BusinessUnitScope,
) -> Context {
    Context {
        indexing: indexing.clone(),
        unit: scope.business_unit.id,
        by: scope.ctx.created_by(),
        trace_id: TraceId::parse(trace_id(request_id)),
        now: state.clock.now(),
        confirmed: None,
    }
}

/// Before an approval or a rejection: the job is in the unit (`404`), and the caller holds
/// `jobs.approve` there (`403`). An API key never does.
pub(crate) async fn require_approve(
    tx: &mut TenantTx,
    scope: &BusinessUnitScope,
    id: JobId,
) -> Result<(), ApiError> {
    let unit = scope.business_unit.id;
    repo::jobs::get(tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require_in(unit, UnitPermission::JobsApprove)?;
    Ok(())
}

/// The user who approves or rejects. `jobs.approve` is held by users only, so a caller that
/// passed the permission check is one.
pub(crate) fn approver(scope: &BusinessUnitScope) -> Result<Approver, ApiError> {
    match scope.ctx.principal {
        Principal::User { user_id, org_role } => Ok(Approver {
            user_id,
            owner: org_role == OrgRole::Owner,
        }),
        Principal::ApiKey { .. } => Err(ApiError::Forbidden),
    }
}

/// A workflow error as the API answers it.
fn conflict(err: WorkflowError) -> ApiError {
    match err {
        WorkflowError::NotFound => ApiError::NotFound,
        WorkflowError::JobState(status) => ApiError::JobTransitionConflict { status },
        WorkflowError::OpeningState(status) => ApiError::OpeningStateConflict { status },
        WorkflowError::SelfApproval => ApiError::SelfApprovalNotAllowed,
        WorkflowError::OfferHoldsOpening => ApiError::OfferHoldsOpening,
        WorkflowError::NotReady(issues) => ApiError::JobNotReady(
            issues
                .into_iter()
                .map(|issue| FieldError::with_code(issue.pointer, issue.code, issue.message))
                .collect(),
        ),
        WorkflowError::Invalid(issues) => ApiError::Validation(
            issues
                .into_iter()
                .map(|issue| FieldError::with_code(issue.pointer, issue.code, issue.message))
                .collect(),
        ),
        WorkflowError::Defect(what) => ApiError::internal(what),
        WorkflowError::Db(err) => err.into(),
    }
}

/// [`conflict`] for a transition that shares the job's lock with offers (offers spec §7.14): its
/// lock waits are bounded (ADR 0007 §1), and the answer carries the configured wait.
pub(crate) fn guarded_conflict(err: WorkflowError, lock_timeout: std::time::Duration) -> ApiError {
    match err {
        WorkflowError::Db(err) => database_error(err, lock_timeout),
        other => conflict(other),
    }
}

/// Commits the transition and answers with the job.
pub(crate) async fn respond(
    mut tx: TenantTx,
    scope: &BusinessUnitScope,
    done: Transition,
    what: &'static str,
) -> Result<Json<JobBody>, ApiError> {
    let pending =
        repo::job_workflow::pending_of(&mut tx, scope.business_unit.id, &[done.job.id]).await?;
    let job_id = done.job.id;
    let status: JobStatus = done.job.status;
    let mut response = body(done.job, &done.openings, pending.first());
    reveal_ideal_profiles(
        &mut tx,
        scope.ctx.permissions(),
        std::slice::from_mut(&mut response),
    )
    .await?;
    tx.commit().await?;
    tracing::info!(
        job_id = %job_id,
        business_unit_id = %scope.business_unit.id,
        status = %status,
        "job {what}"
    );
    Ok(Json(response))
}

/// Submit a job for approval.
///
/// Needs `jobs.manage` in the unit. Moves a ready `draft` to `pending_approval` and records the
/// submission: the headcount, the pay, the guardrail rule set version, and the `warn` rule IDs the
/// approver sees. `422 job-not-ready` lists everything that is missing at once.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/submit",
    tag = "jobs",
    operation_id = "submitJob",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    responses(
        (status = 200, description = "The job after the change.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Job Not Ready: the job is incomplete or has a `block` finding. `errors` lists each problem with a `pointer` and a `code` (`job.<what>_required`, `contract_type.not_in_pack`, `requirements.weights_sum`, or `compliance.<rule_id>`); or Validation Failed: `comment` is too long.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn submit_job(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let webhooks = state.webhook_queue().await?;
    let indexing = state.indexing().await?;
    let mut tx = scope.ctx.tenant_write_committed().await?;
    require_manage(&mut tx, &scope, id).await?;
    let ctx = context(&state, indexing, &request_id, &scope);
    let done = workflow::submit(&mut tx, &ctx, id, webhooks)
        .await
        .map_err(conflict)?;
    respond(tx, &scope, done, "submit").await
}

/// Withdraw a submission.
///
/// Needs `jobs.manage` in the unit. Moves a `pending_approval` job back to `draft` and marks the
/// pending approval `withdrawn`. A JSON body selects the expected pending approval. If the
/// request has no body, the current approval is withdrawn.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/withdraw",
    tag = "jobs",
    operation_id = "withdrawJob",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    request_body(
        content = ref("#/components/schemas/WithdrawRequest"),
        content_type = "application/json",
        description = "Optional. Omit the body to withdraw the current pending submission."
    ),
    responses(
        (status = 200, description = "The job after the change.", body = JobBody),
        (status = 400, description = "Malformed JSON.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job is not pending approval, or the supplied approval ID does not match.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload Too Large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 415, description = "Unsupported Media Type: a nonempty body must be JSON.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: a supplied JSON body needs a valid approval ID.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn withdraw_job(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    request: Option<ApiJson<WithdrawRequest>>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let indexing = state.indexing().await?;
    let mut tx = scope.ctx.tenant_write_committed().await?;
    require_manage(&mut tx, &scope, id).await?;
    let ctx = context(&state, indexing, &request_id, &scope);
    let expected = request.map(|ApiJson(body)| JobApprovalId::from_uuid(body.approval_id));
    let done = workflow::withdraw(&mut tx, &ctx, id, expected)
        .await
        .map_err(conflict)?;
    respond(tx, &scope, done, "withdraw").await
}

/// Unpublish an open job.
///
/// Needs `jobs.manage` in the unit. Moves an `open` job back to `draft`, which hides it from the
/// public until it is approved again.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/unpublish",
    tag = "jobs",
    operation_id = "unpublishJob",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    responses(
        (status = 200, description = "The job after the change.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn unpublish_job(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let indexing = state.indexing().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    require_manage(&mut tx, &scope, id).await?;
    let ctx = context(&state, indexing, &request_id, &scope);
    let done = workflow::unpublish(&mut tx, &ctx, id)
        .await
        .map_err(|error| guarded_conflict(error, state.lock_timeout))?;
    respond(tx, &scope, done, "unpublish").await
}

/// Close a job.
///
/// Needs `jobs.manage` in the unit. Moves a `draft` or `open` job to `closed`, which is final;
/// every `open` opening becomes `cancelled`.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/close",
    tag = "jobs",
    operation_id = "closeJob",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    responses(
        (status = 200, description = "The job after the change.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn close_job(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let indexing = state.indexing().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    require_manage(&mut tx, &scope, id).await?;
    let ctx = context(&state, indexing, &request_id, &scope);
    let done = workflow::close(&mut tx, &ctx, id)
        .await
        .map_err(|error| guarded_conflict(error, state.lock_timeout))?;
    respond(tx, &scope, done, "close").await
}

/// Approve a submission.
///
/// Needs `jobs.approve` in the unit; an API key never holds it. Runs the readiness check and the
/// guardrail again, then opens the job. The user who submitted the job gets `403
/// self-approval-not-allowed`, except an organization owner, whose own approval is recorded as
/// `self_approved`. Of two concurrent decisions exactly one succeeds; the other gets `409`.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/approve",
    tag = "jobs",
    operation_id = "approveJob",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    request_body = ApproveRequest,
    responses(
        (status = 200, description = "The job after the change: `open`.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.approve` in it; or the approver is the user who submitted the job (`self-approval-not-allowed`); or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Job Not Ready: the job is incomplete or has a `block` finding. `errors` lists each problem with a `pointer` and a `code` (`job.<what>_required`, `contract_type.not_in_pack`, `requirements.weights_sum`, or `compliance.<rule_id>`); or Validation Failed: `comment` is too long.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn approve_job(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<ApproveRequest>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let queue = fit::reevaluation_queue(&state, &scope, id).await?;
    let indexing = state.indexing().await?;
    let mut tx = scope.ctx.tenant_write_committed().await?;
    require_approve(&mut tx, &scope, id).await?;
    let approver = approver(&scope)?;
    let ctx = context(&state, indexing, &request_id, &scope);
    let done = workflow::approve(
        &mut tx,
        &ctx,
        id,
        JobApprovalId::from_uuid(request.approval_id),
        approver,
        request.comment.as_deref(),
    )
    .await
    .map_err(conflict)?;
    if done.job.status == JobStatus::Open {
        fit::reevaluate(queue, &mut tx, scope.business_unit.id, id).await?;
    }
    respond(tx, &scope, done, "approve").await
}

/// Reject a submission.
///
/// Needs `jobs.approve` in the unit; an API key never holds it. Returns the `pending_approval`
/// job to `draft`. The comment is required, and it is visible in the approvals list.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/reject",
    tag = "jobs",
    operation_id = "rejectJob",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    request_body = RejectRequest,
    responses(
        (status = 200, description = "The job after the change: `draft`.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.approve` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: `comment` is missing (`comment.required`), too long, or holds control characters; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn reject_job(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
    ApiJson(request): ApiJson<RejectRequest>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let indexing = state.indexing().await?;
    let mut tx = scope.ctx.tenant_write_committed().await?;
    require_approve(&mut tx, &scope, id).await?;
    let approver = approver(&scope)?;
    let ctx = context(&state, indexing, &request_id, &scope);
    let done = workflow::reject(
        &mut tx,
        &ctx,
        id,
        JobApprovalId::from_uuid(request.approval_id),
        approver,
        &request.comment,
    )
    .await
    .map_err(conflict)?;
    respond(tx, &scope, done, "reject").await
}

/// List a job's approvals.
///
/// Needs `jobs.read` in the unit. Every submission of the job, newest first, with who asked, who
/// decided, and the approver's comment.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/approvals",
    tag = "jobs",
    operation_id = "listJobApprovals",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    responses(
        (status = 200, description = "The job's approvals, newest first.", body = ApprovalList),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.read` in it.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), or no such job in the unit.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_job_approvals(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_id)): Path<(String, String)>,
) -> Result<Json<ApprovalList>, ApiError> {
    let id = job_id(&raw_id)?;
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_tx().await?;
    repo::jobs::get(&mut tx, unit, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    scope.ctx.require_in(unit, UnitPermission::JobsRead)?;
    let approvals = repo::job_workflow::list(&mut tx, unit, id).await?;
    let principals: Vec<_> = approvals
        .iter()
        .flat_map(|approval| [Some(approval.submitted_by), approval.decided_by])
        .flatten()
        .collect();
    let names = repo::job_workflow::principal_names(&mut tx, &principals).await?;
    tx.commit().await?;
    let masker = PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: unit,
    };
    // A user's name is personal data (spec §9.1); an API key's name is not.
    let names: Vec<_> = names
        .into_iter()
        .filter_map(|(principal, name)| match principal {
            CreatedBy::User(_) => masker
                .field(PiiField::FullName, "name", &name, &mut Vec::new())
                .map(|shown| (principal, shown)),
            CreatedBy::ApiKey(_) | CreatedBy::Candidate(_) => Some((principal, name)),
        })
        .collect();
    Ok(Json(ApprovalList {
        items: approvals
            .into_iter()
            .map(|approval| approval_body(approval, &names))
            .collect(),
    }))
}

/// Fill an opening.
///
/// Needs `jobs.manage` in the unit. Moves an `open` opening to `filled`, only while the job is
/// `open`. When it was the job's last open opening, the job becomes `filled`.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/fill",
    tag = "jobs",
    operation_id = "fillJobOpening",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
        ("opening_id" = String, Path, format = "uuid", description = "The opening's ID."),
    ),
    responses(
        (status = 200, description = "The job after the change.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), no such job in the unit, or no such opening in the job.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn fill_job_opening(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id, raw_opening)): Path<(String, String, String)>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let opening = opening_id(&raw_opening)?;
    let indexing = state.indexing().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    require_manage(&mut tx, &scope, id).await?;
    let ctx = context(&state, indexing, &request_id, &scope);
    let done = openings::fill(&mut tx, &ctx, id, opening)
        .await
        .map_err(|error| guarded_conflict(error, state.lock_timeout))?;
    respond(tx, &scope, done, "opening fill").await
}

/// Cancel an opening.
///
/// Needs `jobs.manage` in the unit. Moves an `open` opening to `cancelled`, only while the job is
/// `open`. A job left without an open opening becomes `filled` when another opening is filled,
/// else `closed`.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/cancel",
    tag = "jobs",
    operation_id = "cancelJobOpening",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
        ("opening_id" = String, Path, format = "uuid", description = "The opening's ID."),
    ),
    responses(
        (status = 200, description = "The job after the change.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), no such job in the unit, or no such opening in the job.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn cancel_job_opening(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id, raw_opening)): Path<(String, String, String)>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let opening = opening_id(&raw_opening)?;
    let indexing = state.indexing().await?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    require_manage(&mut tx, &scope, id).await?;
    let ctx = context(&state, indexing, &request_id, &scope);
    let done = openings::cancel(&mut tx, &ctx, id, opening)
        .await
        .map_err(|error| guarded_conflict(error, state.lock_timeout))?;
    respond(tx, &scope, done, "opening cancel").await
}

/// Reopen a filled opening.
///
/// Needs `jobs.manage` in the unit. Moves a `filled` opening back to `open` (a hire that fell
/// through), while the job is `open` or `filled`. A `filled` job becomes `open` again; its
/// headcount was already approved.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/openings/{opening_id}/reopen",
    tag = "jobs",
    operation_id = "reopenJobOpening",
    params(
        ("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
        ("opening_id" = String, Path, format = "uuid", description = "The opening's ID."),
    ),
    responses(
        (status = 200, description = "The job after the change.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read the unit or lacks `jobs.manage` in it; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization (or it is archived and the caller lacks `business_units.manage`), no such job in the unit, or no such opening in the job.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job State Conflict: the job's or the opening's status does not allow the operation. `detail` names the status.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn reopen_job_opening(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw_id, raw_opening)): Path<(String, String, String)>,
) -> Result<Json<JobBody>, ApiError> {
    let id = job_id(&raw_id)?;
    let opening = opening_id(&raw_opening)?;
    let queue = fit::reevaluation_queue(&state, &scope, id).await?;
    let indexing = state.indexing().await?;
    let mut tx = scope.ctx.tenant_write_committed().await?;
    require_manage(&mut tx, &scope, id).await?;
    let ctx = context(&state, indexing, &request_id, &scope);
    let done = openings::reopen(&mut tx, &ctx, id, opening)
        .await
        .map_err(conflict)?;
    if done.job.status == JobStatus::Open {
        fit::reevaluate(queue, &mut tx, scope.business_unit.id, id).await?;
    }
    respond(tx, &scope, done, "opening reopen").await
}
