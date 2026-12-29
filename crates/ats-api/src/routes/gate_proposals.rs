//! Gate decision proposals (MCP spec §6.3a, §7.3a; ADR 0020 B1, B2).
//!
//! `ats_submit_human_gate_decision` proposes through [`propose_job_decision`], which holds the
//! decision to every rule of the REST route and records it without deciding. The person then
//! confirms or cancels it here, with their own session.

use crate::error::Query;
use ats_core::auth::OrgRole;
use ats_core::gate_proposals::{self, Decision, NewProposal, Proposal, Status};
use ats_core::ids::{BusinessUnitId, JobApprovalId, JobId, McpGateProposalId};
use ats_core::jobs::JobStatus;
use ats_core::jobs::workflow::{self, WorkflowError};
use ats_core::privacy::audit::{ProposalConfirmation, TraceId};
use ats_core::repo;
use ats_core::tenancy::TenantTx;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope, scope};
use crate::error::{ApiError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::fit;
use crate::routes::job_workflow::{approver, context, guarded_conflict, require_approve, respond};
use crate::routes::jobs::JobBody;
use crate::routes::team::{database_error, path_id};

/// The page size of the list.
const PAGE: u32 = 50;

/// A job approval decision to propose.
pub struct JobDecision {
    pub job_id: JobId,
    pub approval_id: JobApprovalId,
    pub decision: Decision,
    pub comment: Option<String>,
}

/// What a recorded proposal answers.
#[derive(Serialize)]
pub struct Receipt {
    pub status: &'static str,
    pub proposal_id: Uuid,
    pub expires_at: String,
    pub confirm_path: String,
}

/// Locks, in the order of ADR 0020 B1, what authenticated the `/mcp` call, and requires it to be
/// live still: the MCP key or the session, and the active user. Returns the user's organization
/// role as locked.
async fn require_live_caller(
    tx: &mut TenantTx,
    state: &AppState,
    ctx: &AuthContext,
) -> Result<OrgRole, ApiError> {
    let user_id = ctx.user_id().ok_or(ApiError::Forbidden)?;
    let lock_timeout = state.lock_timeout;
    let db = |error| database_error(error, lock_timeout);
    if let Some(key) = ctx.mcp_key_id()
        && !gate_proposals::share_live_key(tx, key, user_id, state.clock.as_ref())
            .await
            .map_err(db)?
    {
        return Err(ApiError::Unauthenticated);
    }
    let role = gate_proposals::share_active_user(tx, user_id)
        .await
        .map_err(db)?
        .ok_or(ApiError::Unauthenticated)?;
    if let Some(session) = ctx.session()
        && !gate_proposals::share_live_session(
            tx,
            session.session_id(),
            user_id,
            state.clock.as_ref(),
        )
        .await
        .map_err(db)?
    {
        return Err(ApiError::Unauthenticated);
    }
    Ok(role)
}

/// The caller's scope of unit `id` as it stands under the authorization locks `tx` holds: the
/// decision is never made on what the request arrived with (ADR 0007 §1, ADR 0020 B1).
async fn locked_scope(
    tx: &mut TenantTx,
    ctx: &AuthContext,
    role: OrgRole,
    id: BusinessUnitId,
) -> Result<BusinessUnitScope, ApiError> {
    let user_id = ctx.user_id().ok_or(ApiError::Forbidden)?;
    let memberships = repo::memberships::for_user(tx, user_id).await?;
    let ctx = ctx.with_locked_access(role, memberships);
    let unit = repo::business_units::get(tx, id).await?;
    let business_unit = scope::resolve(ctx.permissions(), unit)?;
    Ok(BusinessUnitScope { ctx, business_unit })
}

/// Records `decision` as the caller's pending proposal, when the REST approve or reject route
/// would accept it now. No gate row, job, or gate audit row changes.
pub(crate) async fn propose_job_decision(
    state: &AppState,
    scope: &BusinessUnitScope,
    decision: JobDecision,
    trace_id: &str,
) -> Result<Receipt, ApiError> {
    let ctx = &scope.ctx;
    let user_id = ctx.user_id().ok_or(ApiError::Forbidden)?;
    let lock_timeout = state.lock_timeout;
    let db = |error| database_error(error, lock_timeout);
    let indexing = state.indexing().await?;
    let mut tx = ctx.guarded_tx(lock_timeout).await?;
    // Exclusive: two proposals of one person, and a revocation of their keys, take turns.
    repo::authorization::lock_user(&mut tx, user_id)
        .await
        .map_err(db)?;
    let role = require_live_caller(&mut tx, state, ctx).await?;
    let scope = &locked_scope(&mut tx, ctx, role, scope.business_unit.id).await?;
    let ctx = &scope.ctx;
    require_approve(&mut tx, scope, decision.job_id).await?;
    let approver = approver(scope)?;
    let request_id = None;
    let mut job_context = context(state, indexing, &request_id, scope);
    job_context.trace_id = TraceId::parse(trace_id);
    workflow::check_decision(
        &mut tx,
        &job_context,
        decision.job_id,
        decision.approval_id,
        approver,
        decision.decision == Decision::Reject,
        decision.comment.as_deref(),
    )
    .await
    .map_err(|error| guarded_conflict(error, lock_timeout))?;
    let (id, expires_at) = gate_proposals::record(
        &mut tx,
        NewProposal {
            business_unit_id: scope.business_unit.id,
            user_id,
            via_api_key_id: ctx.mcp_key_id(),
            job_id: decision.job_id,
            approval_id: decision.approval_id,
            decision: decision.decision,
            comment: decision.comment.as_deref(),
            actor: ctx.actor(),
            trace_id: job_context.trace_id.clone(),
            now: state.clock.now(),
        },
    )
    .await
    .map_err(db)?;
    tx.commit().await?;
    Ok(Receipt {
        status: "pending_confirmation",
        proposal_id: id.as_uuid(),
        expires_at: expires_at.to_string(),
        confirm_path: format!("/v1/me/gate-proposals/{id}/confirm"),
    })
}

/// A gate decision proposal of the signed-in person.
#[derive(Serialize, ToSchema)]
pub struct GateProposalBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    /// `job_approval`.
    pub gate: String,
    /// The job, for `job_approval`.
    #[schema(value_type = String, format = "uuid")]
    pub subject_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub business_unit_id: Uuid,
    /// `approve` or `reject`.
    pub decision: String,
    /// Untrusted text: render it as plain text.
    pub comment: Option<String>,
    /// `tlv_<key_id>` of the MCP key that proposed it; `null` for a playground call.
    pub via_key_prefix: Option<String>,
    #[schema(format = "date-time")]
    pub expires_at: String,
    /// `pending`, `confirmed`, `superseded`, `expired`, or `cancelled`.
    pub status: String,
}

#[derive(Serialize, ToSchema)]
pub struct GateProposalList {
    /// Newest first.
    pub items: Vec<GateProposalBody>,
    /// Pass it as `cursor` for the next page; `null` on the last page.
    pub next_cursor: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct GateProposalsQuery {
    /// `pending` (default), `confirmed`, `superseded`, `expired`, or `cancelled`.
    #[serde(default)]
    pub status: Option<String>,
    /// The `next_cursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

fn body(proposal: Proposal) -> GateProposalBody {
    GateProposalBody {
        id: proposal.id.as_uuid(),
        gate: proposal.gate.as_str().to_owned(),
        subject_id: proposal.job_id.as_uuid(),
        business_unit_id: proposal.business_unit_id.as_uuid(),
        decision: proposal.decision.as_str().to_owned(),
        comment: proposal.comment,
        via_key_prefix: proposal.via_key_prefix,
        expires_at: proposal.expires_at.to_string(),
        status: proposal.status.as_str().to_owned(),
    }
}

fn decode_cursor(text: &str) -> Option<(Timestamp, McpGateProposalId)> {
    let (micros, id) = text.split_once('_')?;
    Some((
        Timestamp::from_microsecond(micros.parse().ok()?).ok()?,
        McpGateProposalId::from_uuid(Uuid::try_parse(id).ok()?),
    ))
}

/// List your gate decision proposals.
///
/// Needs a signed-in person. Proposals are deleted 30 days after they stop being pending.
#[utoipa::path(
    get,
    path = "/v1/me/gate-proposals",
    tag = "mcp",
    operation_id = "listMyGateProposals",
    params(GateProposalsQuery),
    responses(
        (status = 200, description = "A page of your proposals.", body = GateProposalList),
        (status = 400, description = "Malformed request: unknown status or cursor.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: an API key.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_my_gate_proposals(
    State(state): State<AppState>,
    ctx: AuthContext,
    Query(query): Query<GateProposalsQuery>,
) -> Result<Json<GateProposalList>, ApiError> {
    ctx.require_user_session()?;
    let user_id = ctx.user_id().ok_or(ApiError::Forbidden)?;
    let status = match query.status.as_deref() {
        None => Status::Pending,
        Some(text) => Status::parse(text).ok_or(ApiError::MalformedQuery)?,
    };
    let after = query
        .cursor
        .as_deref()
        .map(|text| decode_cursor(text).ok_or(ApiError::MalformedQuery))
        .transpose()?;
    let mut tx = ctx.tenant_tx().await?;
    let mut found =
        gate_proposals::page(&mut tx, user_id, status, after, PAGE + 1, state.clock.now()).await?;
    tx.commit().await?;
    let more = found.len() > PAGE as usize;
    found.truncate(PAGE as usize);
    let next_cursor = found
        .last()
        .filter(|_| more)
        .map(|last| format!("{}_{}", last.created_at.as_microsecond(), last.id));
    Ok(Json(GateProposalList {
        items: found.into_iter().map(body).collect(),
        next_cursor,
    }))
}

/// Why `proposal` cannot be confirmed any more, by its status.
fn refusal(status: Status) -> Option<&'static str> {
    match status {
        Status::Pending => None,
        Status::Confirmed => Some("proposal-used"),
        Status::Expired => Some("proposal-expired"),
        Status::Superseded | Status::Cancelled => Some("proposal-stale"),
    }
}

/// Closes a proposal that can no longer be confirmed, keeps that, and answers `409`.
async fn refuse(
    mut tx: TenantTx,
    state: &AppState,
    proposal: &Proposal,
    status: Status,
    code: &'static str,
) -> Result<Json<JobBody>, ApiError> {
    gate_proposals::close(&mut tx, proposal.id, status, state.clock.now())
        .await
        .map_err(|error| database_error(error, state.lock_timeout))?;
    tx.commit().await?;
    Err(ApiError::ProposalConflict { code })
}

/// Confirm a gate decision proposal.
///
/// Needs the proposing person's own session and, in the job's unit, `jobs.approve` now. Makes the
/// proposed decision as that person, once, if the submission it was made for is still pending and
/// the key that proposed it is still live.
#[utoipa::path(
    post,
    path = "/v1/me/gate-proposals/{proposal_id}/confirm",
    tag = "mcp",
    operation_id = "confirmGateProposal",
    params(("proposal_id" = String, Path, format = "uuid", description = "The proposal's ID.")),
    responses(
        (status = 200, description = "The job after the decision, as the approve or reject route answers.", body = JobBody),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: an API key, or you lack `jobs.approve` in the unit; or `self-approval-not-allowed`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: you have no such proposal.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict with `code` `proposal-stale`, `proposal-expired`, or `proposal-used`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Job Not Ready, or Validation Failed, as the approve and reject routes answer.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn confirm_gate_proposal(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    Path(raw_id): Path<String>,
) -> Result<Json<JobBody>, ApiError> {
    ctx.require_user_session()?;
    let session = ctx.session().ok_or(ApiError::Forbidden)?;
    let (user_id, session_id) = (session.user_id(), session.session_id());
    let id = McpGateProposalId::from_uuid(path_id(&raw_id)?);
    let lock_timeout = state.lock_timeout;
    let db = |error| database_error(error, lock_timeout);

    // The unit, the job, and the key of a proposal never change: read them to know what to lock.
    let mut read = ctx.tenant_tx().await?;
    let found = gate_proposals::get(&mut read, user_id, id, state.clock.now())
        .await?
        .ok_or(ApiError::NotFound)?;
    read.commit().await?;
    let scope = BusinessUnitScope::for_unit(ctx.clone(), found.business_unit_id).await?;
    let queue = match found.decision {
        Decision::Approve => fit::reevaluation_queue(&state, &scope, found.job_id).await?,
        Decision::Reject => None,
    };
    let indexing = state.indexing().await?;

    let mut tx = ctx.guarded_tx(lock_timeout).await?;
    // Shared: a revocation or a password change in progress finishes first.
    repo::authorization::share_user(&mut tx, user_id)
        .await
        .map_err(db)?;
    let key_live = match found.via_api_key_id {
        Some(key) => gate_proposals::share_live_key(&mut tx, key, user_id, state.clock.as_ref())
            .await
            .map_err(db)?,
        None => true,
    };
    let role = gate_proposals::share_active_user(&mut tx, user_id)
        .await
        .map_err(db)?;
    if !gate_proposals::share_live_session(&mut tx, session_id, user_id, state.clock.as_ref())
        .await
        .map_err(db)?
    {
        return Err(ApiError::Unauthenticated);
    }
    let proposal = gate_proposals::lock(&mut tx, user_id, id, state.clock.now())
        .await
        .map_err(db)?
        .ok_or(ApiError::NotFound)?;
    if let Some(code) = refusal(proposal.status) {
        // An expired proposal that is still stored as pending is closed here.
        return refuse(tx, &state, &proposal, proposal.status, code).await;
    }
    let Some(role) = role.filter(|_| key_live) else {
        return refuse(tx, &state, &proposal, Status::Cancelled, "proposal-stale").await;
    };
    let scope = locked_scope(&mut tx, &ctx, role, proposal.business_unit_id).await?;
    require_approve(&mut tx, &scope, proposal.job_id).await?;
    let approver = approver(&scope)?;
    let mut job_context = context(&state, indexing, &request_id, &scope);
    job_context.confirmed = Some(ProposalConfirmation {
        proposal_id: proposal.id,
        via_api_key_id: proposal.via_api_key_id,
    });
    let reject = proposal.decision == Decision::Reject;
    let checked = workflow::check_decision(
        &mut tx,
        &job_context,
        proposal.job_id,
        proposal.approval_id,
        approver,
        reject,
        proposal.comment.as_deref(),
    )
    .await;
    match checked {
        Ok(()) => {}
        // The job was withdrawn, decided, or submitted again since the proposal.
        Err(WorkflowError::JobState(_) | WorkflowError::NotFound) => {
            return refuse(tx, &state, &proposal, Status::Superseded, "proposal-stale").await;
        }
        Err(error) => return Err(guarded_conflict(error, lock_timeout)),
    }
    let done = if reject {
        workflow::reject(
            &mut tx,
            &job_context,
            proposal.job_id,
            proposal.approval_id,
            approver,
            proposal.comment.as_deref().unwrap_or_default(),
        )
        .await
    } else {
        workflow::approve(
            &mut tx,
            &job_context,
            proposal.job_id,
            proposal.approval_id,
            approver,
            proposal.comment.as_deref(),
        )
        .await
    }
    .map_err(|error| guarded_conflict(error, lock_timeout))?;
    if done.job.status == JobStatus::Open {
        fit::reevaluate(queue, &mut tx, scope.business_unit.id, proposal.job_id).await?;
    }
    gate_proposals::close(&mut tx, proposal.id, Status::Confirmed, job_context.now)
        .await
        .map_err(db)?;
    tracing::info!(
        proposal_id = %proposal.id,
        trace_id = trace_id(&request_id),
        "gate proposal confirmed"
    );
    respond(tx, &scope, done, "confirm").await
}

/// Cancel a gate decision proposal.
///
/// Needs the proposing person's own session. A proposal that is no longer pending stays as it is.
#[utoipa::path(
    delete,
    path = "/v1/me/gate-proposals/{proposal_id}",
    tag = "mcp",
    operation_id = "cancelGateProposal",
    params(("proposal_id" = String, Path, format = "uuid", description = "The proposal's ID.")),
    responses(
        (status = 204, description = "The proposal is not pending."),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: an API key; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: you have no such proposal.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn cancel_gate_proposal(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    ctx.require_user_session()?;
    let session = ctx.session().ok_or(ApiError::Forbidden)?;
    let (user_id, session_id) = (session.user_id(), session.session_id());
    let id = McpGateProposalId::from_uuid(path_id(&raw_id)?);
    let db = |error| database_error(error, state.lock_timeout);
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    repo::authorization::share_user(&mut tx, user_id)
        .await
        .map_err(db)?;
    gate_proposals::share_active_user(&mut tx, user_id)
        .await
        .map_err(db)?
        .ok_or(ApiError::Unauthenticated)?;
    if !gate_proposals::share_live_session(&mut tx, session_id, user_id, state.clock.as_ref())
        .await
        .map_err(db)?
    {
        return Err(ApiError::Unauthenticated);
    }
    let proposal = gate_proposals::lock(&mut tx, user_id, id, state.clock.now())
        .await
        .map_err(db)?
        .ok_or(ApiError::NotFound)?;
    // One that expired while still stored as pending is closed as what it is.
    let status = match proposal.status {
        Status::Expired => Status::Expired,
        _ => Status::Cancelled,
    };
    gate_proposals::close(&mut tx, proposal.id, status, state.clock.now())
        .await
        .map_err(db)?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
