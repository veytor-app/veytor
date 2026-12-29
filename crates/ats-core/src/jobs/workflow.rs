//! The approval gate (job requisitions spec §7.4; ADR 0005 §1): the one module that changes a
//! job's status. One public function per transition: [`submit`], [`withdraw`], [`approve`],
//! [`reject`], [`unpublish`], and [`close`]; [`super::openings`] holds `fill`, `cancel`, and
//! `reopen`, which change an opening and let the job follow.
//!
//! Every transition runs in the caller's [`TenantTx`] and locks, in this order, the job's row
//! (`SELECT … FOR UPDATE`, filtered on organization, business unit, and ID), then the job's
//! openings in `id` order, then the pending approval. Two transitions of one job therefore
//! serialize on the job row, and never deadlock. After the lock, a transition checks the current
//! status against its allowed source statuses (`JobState` otherwise, naming the status), and
//! writes with the expected status in the `WHERE` clause. Of two concurrent approvals, or an
//! approval and a withdrawal, the second waits for the first, sees the new status, and fails
//! with `JobState`.
//!
//! Each transition appends its `audit_logs` row in the same transaction, with IDs, statuses,
//! and rule IDs only: never the comment or any job text (spec §4, §7.4).

use std::fmt;

use jiff::Timestamp;

use crate::country_packs::{CountryPackRegistry, Severity};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobApprovalId, JobId, UserId};
use crate::jobs::drafts::JobIssue;
use crate::jobs::guardrail::{ComplianceReport, JobGuardrail};
use crate::jobs::indexing::{Indexing, IndexingAction};
use crate::jobs::{ApprovalDecision, JobContent, JobStatus, OpeningStatus};
use crate::privacy::audit::{
    Actor, AuditEvent, NewAuditEntry, ProposalConfirmation, Subject, TraceId,
};
use crate::repo;
use crate::repo::candidates::CreatedBy;
use crate::repo::jobs::{Job, Opening};
use crate::tenancy::TenantTx;
use crate::webhooks::{self, GateEvent, WebhookQueue};

pub mod openings;
#[path = "../repo/job_workflow.rs"]
mod repository;

use repository::NewApproval;
pub use repository::{JobApproval, UNIT_QUERIES, list, pending_of, principal_names};

/// Test support for simulating a rule set change between submission and decision.
#[cfg(feature = "test-support")]
pub mod testing {
    use super::*;

    /// Runs approval with a changed guardrail rule set.
    pub async fn approve_with_rules(
        tx: &mut TenantTx,
        ctx: &Context,
        id: JobId,
        approval_id: JobApprovalId,
        approver: Approver,
        rules: &crate::jobs::guardrail::RuleSets<'_>,
    ) -> Result<Transition, WorkflowError> {
        approve_with_check(tx, ctx, id, approval_id, approver, None, &|content| {
            JobGuardrail::check_with(content, rules)
        })
        .await
    }
}

/// The longest approver comment, in characters (spec §5.4).
pub const MAX_COMMENT_CHARS: usize = 1_000;

/// Who makes a transition, where, and when.
#[derive(Debug, Clone)]
pub struct Context {
    pub unit: BusinessUnitId,
    /// The principal; it is recorded on the approval and in the audit trail.
    pub by: CreatedBy,
    pub trace_id: Option<TraceId>,
    pub now: Timestamp,
    /// Set when the decision confirms a proposal of `/mcp`, for the decision's audit row.
    pub confirmed: Option<ProposalConfirmation>,
    /// Tells Google about the job page, when this deployment has a public address.
    pub indexing: Indexing,
}

/// A user who approves or rejects (users only: never an API key, spec §7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Approver {
    pub user_id: UserId,
    /// An organization `owner`: the one exception to the separation of duties (Q1).
    pub owner: bool,
}

/// One thing a job lacks to be submitted or approved (spec §7.4, "Ready to submit").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadinessIssue {
    /// JSON pointer into the job, such as `/contract_type`.
    pub pointer: String,
    /// A stable code: `job.<what>_required`, or `compliance.<rule_id>` for a finding.
    pub code: String,
    /// `en-US`, safe to show; never the job's own text.
    pub message: &'static str,
}

/// Why a transition did not happen.
#[derive(Debug, thiserror::Error)]
pub enum WorkflowError {
    /// No such job, or no such opening, in the unit.
    #[error("not found")]
    NotFound,
    /// The job's status does not allow the operation. Carries the current status.
    #[error("job state conflict")]
    JobState(JobStatus),
    /// The opening's status does not allow the operation. Carries the current status.
    #[error("opening state conflict")]
    OpeningState(OpeningStatus),
    /// A live offer holds an opening the operation would take away (offers spec §7.14).
    #[error("an offer holds the opening")]
    OfferHoldsOpening,
    /// The approver is the user who submitted the job, and is not an owner (spec §7.4, Q1).
    #[error("self approval not allowed")]
    SelfApproval,
    /// The job is incomplete or has a `block` finding.
    #[error("job not ready")]
    NotReady(Vec<ReadinessIssue>),
    /// The request's own fields are invalid (a missing rejection comment).
    #[error("invalid")]
    Invalid(Vec<JobIssue>),
    /// A conditional write changed no row while the lock was held, or the data broke an
    /// invariant: a defect, never a client error.
    #[error("workflow defect: {0}")]
    Defect(&'static str),
    #[error(transparent)]
    Db(#[from] DbError),
}

/// A job and its openings after a transition.
#[derive(Clone)]
pub struct Transition {
    pub job: Job,
    pub openings: Vec<Opening>,
}

impl fmt::Debug for Transition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transition")
            .field("job", &self.job)
            .finish_non_exhaustive()
    }
}

/// The job's status after its openings changed (ADR 0005 §1): the rule that makes a job follow
/// its openings, as a pure function. A job that is not `open` or `filled` does not follow them,
/// and `closed` is final. An `open` or `filled` job with an open opening is `open`; with none,
/// `filled` when at least one opening is filled, else `closed`.
pub fn status_after_openings(current: JobStatus, openings: &[OpeningStatus]) -> JobStatus {
    match current {
        JobStatus::Open | JobStatus::Filled => {
            if openings.contains(&OpeningStatus::Open) {
                JobStatus::Open
            } else if openings.contains(&OpeningStatus::Filled) {
                JobStatus::Filled
            } else {
                JobStatus::Closed
            }
        }
        other => other,
    }
}

pub(crate) fn actor(by: CreatedBy) -> Actor {
    match by {
        CreatedBy::User(id) => Actor::User(id),
        CreatedBy::ApiKey(id) => Actor::ApiKey(id),
        CreatedBy::Candidate(id) => Actor::Candidate(id),
    }
}

async fn audit(
    tx: &mut TenantTx,
    ctx: &Context,
    job: JobId,
    event: AuditEvent,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(ctx.unit),
            actor: actor(ctx.by),
            subject: Subject::Job(job),
            event,
            trace_id: ctx.trace_id.clone(),
            occurred_at: ctx.now,
        },
    )
    .await?;
    Ok(())
}

/// Locks the job's row (the first lock of every transition), or `NotFound`.
async fn lock_job(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
) -> Result<Job, WorkflowError> {
    repo::jobs::get_for_update(tx, unit, id)
        .await?
        .ok_or(WorkflowError::NotFound)
}

/// Refuses to take a job from a live offer. Called under the job's lock, which every submission
/// and dispatch of an offer waits for.
async fn require_no_offer(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
) -> Result<(), WorkflowError> {
    if crate::offers::holds_opening(tx, unit, id, None).await? {
        Err(WorkflowError::OfferHoldsOpening)
    } else {
        Ok(())
    }
}

/// The job and its openings as a transition returns them.
async fn finish(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
) -> Result<Transition, WorkflowError> {
    let job = repo::jobs::get(tx, unit, id)
        .await?
        .ok_or(WorkflowError::Defect("a locked job vanished"))?;
    let openings = repo::jobs::openings(tx, unit, &[id]).await?;
    Ok(Transition { job, openings })
}

fn require_status(job: &Job, allowed: &[JobStatus]) -> Result<(), WorkflowError> {
    if allowed.contains(&job.status) {
        Ok(())
    } else {
        Err(WorkflowError::JobState(job.status))
    }
}

fn changed(done: bool) -> Result<(), WorkflowError> {
    if done {
        Ok(())
    } else {
        Err(WorkflowError::Defect(
            "a conditional write changed no row while the lock was held",
        ))
    }
}

/// What a job lacks to be submitted or approved (spec §7.4): a title, a description, a contract
/// type of its pack, criteria with weights summing to 100, an `open` opening, and no `block`
/// finding in `report`. Empty when it is ready.
pub fn readiness(
    job: &Job,
    openings: &[Opening],
    report: &ComplianceReport,
) -> Vec<ReadinessIssue> {
    let content = &job.content;
    let mut issues = Vec::new();
    let mut add = |pointer: &str, code: &str, message: &'static str| {
        issues.push(ReadinessIssue {
            pointer: pointer.to_owned(),
            code: code.to_owned(),
            message,
        });
    };
    if content.title.trim().is_empty() {
        add("/title", "job.title_required", "The job needs a title.");
    }
    if content.description.trim().is_empty() {
        add(
            "/description",
            "job.description_required",
            "The job needs a description.",
        );
    }
    match content.contract_type.as_deref() {
        None => add(
            "/contract_type",
            "job.contract_type_required",
            "The job needs a contract type.",
        ),
        Some(id) => {
            let known = CountryPackRegistry::contract_types(content.location.country)
                .iter()
                .any(|kind| kind.id == id);
            if !known {
                add(
                    "/contract_type",
                    "contract_type.not_in_pack",
                    "The contract type is not one of the country's contract types.",
                );
            }
        }
    }
    let criteria = &content.requirements.criteria;
    if criteria.is_empty() {
        add(
            "/requirements_json/criteria",
            "job.criteria_required",
            "The job needs at least one criterion.",
        );
    } else if criteria.iter().map(|c| u32::from(c.weight)).sum::<u32>() != 100 {
        add(
            "/requirements_json/criteria",
            "requirements.weights_sum",
            "The criteria weights must add up to 100.",
        );
    }
    if !openings.iter().any(|o| o.status == OpeningStatus::Open) {
        add(
            "/openings",
            "job.opening_required",
            "The job needs at least one open opening.",
        );
    }
    for finding in report
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Block)
    {
        issues.push(ReadinessIssue {
            pointer: finding.pointer.clone(),
            code: finding.code(),
            message: "The text or the pay breaks a legal guardrail rule.",
        });
    }
    issues
}

/// The rule IDs of the `warn` findings, sorted and without repeats.
fn warning_rule_ids(report: &ComplianceReport) -> Vec<String> {
    let mut ids: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Warn)
        .map(|f| f.rule_id.to_owned())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

fn headcount(openings: &[Opening]) -> u32 {
    let n = openings
        .iter()
        .filter(|o| o.status != OpeningStatus::Cancelled)
        .count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// `draft` → `pending_approval`: records the submission (the headcount, the pay, the rule set
/// version, the `warn` rule IDs). `JobState` unless a draft; `NotReady` when the job is not
/// ready to submit.
pub async fn submit(
    tx: &mut TenantTx,
    ctx: &Context,
    id: JobId,
    webhooks: &dyn WebhookQueue,
) -> Result<Transition, WorkflowError> {
    let job = lock_job(tx, ctx.unit, id).await?;
    require_status(&job, &[JobStatus::Draft])?;
    let openings = repository::lock_openings(tx, ctx.unit, id).await?;
    let report = JobGuardrail::check(&job.content);
    let issues = readiness(&job, &openings, &report);
    if !issues.is_empty() {
        return Err(WorkflowError::NotReady(issues));
    }
    let approval = NewApproval {
        id: JobApprovalId::new(),
        submitted_by: ctx.by,
        headcount: headcount(&openings),
        salary_min_cents: job.content.salary.map(|s| s.min_minor_units),
        salary_max_cents: job.content.salary.map(|s| s.max_minor_units),
        currency: job.content.currency.as_str().to_owned(),
        salary_period: job.content.salary.map(|s| s.period),
        rules_version: report.rules_version.clone(),
        warning_rule_ids: warning_rule_ids(&report),
    };
    repository::insert_approval(tx, ctx.unit, id, &approval, ctx.now).await?;
    changed(
        repository::set_job_status(
            tx,
            ctx.unit,
            id,
            JobStatus::Draft,
            JobStatus::PendingApproval,
            false,
            ctx.now,
        )
        .await?,
    )?;
    audit(
        tx,
        ctx,
        id,
        AuditEvent::JobSubmitted {
            approval_id: approval.id,
            headcount: approval.headcount,
            rules_version: approval.rules_version,
            warning_rule_ids: approval.warning_rule_ids,
        },
    )
    .await?;
    let transition = finish(tx, ctx.unit, id).await?;
    // Last: webhook rows come last in every lock order (ADR 0020 B3).
    webhooks::emit(
        tx,
        webhooks,
        GateEvent::JobApprovalRequested {
            business_unit_id: ctx.unit,
            job_id: id,
            approval_id: approval.id,
            submitted_by_user_id: match ctx.by {
                CreatedBy::User(user) => Some(user),
                CreatedBy::ApiKey(_) | CreatedBy::Candidate(_) => None,
            },
        },
        ctx.now,
    )
    .await?;
    Ok(transition)
}

/// The pending approval of a `pending_approval` job, locked. The partial unique index and this
/// module keep exactly one while the job is pending.
async fn pending_approval(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
) -> Result<JobApproval, WorkflowError> {
    repository::lock_pending(tx, unit, id)
        .await?
        .ok_or(WorkflowError::Defect(
            "a pending_approval job has no pending approval",
        ))
}

/// `pending_approval` → `draft`: marks the pending approval `withdrawn`.
pub async fn withdraw(
    tx: &mut TenantTx,
    ctx: &Context,
    id: JobId,
    expected_approval: Option<JobApprovalId>,
) -> Result<Transition, WorkflowError> {
    let (_, approval) = lock_current_submission(tx, ctx, id, expected_approval).await?;
    changed(
        repository::decide(
            tx,
            ctx.unit,
            id,
            approval.id,
            ApprovalDecision::Withdrawn,
            ctx.by,
            None,
            false,
            ctx.now,
        )
        .await?,
    )?;
    changed(
        repository::set_job_status(
            tx,
            ctx.unit,
            id,
            JobStatus::PendingApproval,
            JobStatus::Draft,
            false,
            ctx.now,
        )
        .await?,
    )?;
    audit(
        tx,
        ctx,
        id,
        AuditEvent::JobWithdrawn {
            approval_id: approval.id,
        },
    )
    .await?;
    finish(tx, ctx.unit, id).await
}

/// Locks the job, openings, and pending approval. If supplied, the expected ID must match.
async fn lock_current_submission(
    tx: &mut TenantTx,
    ctx: &Context,
    id: JobId,
    expected_approval: Option<JobApprovalId>,
) -> Result<(Job, JobApproval), WorkflowError> {
    let job = lock_job(tx, ctx.unit, id).await?;
    require_status(&job, &[JobStatus::PendingApproval])?;
    repository::lock_openings(tx, ctx.unit, id).await?;
    let approval = pending_approval(tx, ctx.unit, id).await?;
    if expected_approval.is_some_and(|expected| expected != approval.id) {
        return Err(WorkflowError::JobState(job.status));
    }
    Ok((job, approval))
}

/// `pending_approval` → `open`.
///
/// Runs the readiness check and the guardrail of the running build again on the job's content
/// as it is now (a newer build may have newer rules). The approver must be a different user
/// from the submitter (`SelfApproval`), except an owner, whose own approval is recorded as
/// `self_approved` (Q1). Records the decision, sets `opened_at`, and opens the job.
pub async fn approve(
    tx: &mut TenantTx,
    ctx: &Context,
    id: JobId,
    approval_id: JobApprovalId,
    approver: Approver,
    comment: Option<&str>,
) -> Result<Transition, WorkflowError> {
    approve_with_check(
        tx,
        ctx,
        id,
        approval_id,
        approver,
        comment,
        &JobGuardrail::check,
    )
    .await
}

async fn approve_with_check(
    tx: &mut TenantTx,
    ctx: &Context,
    id: JobId,
    approval_id: JobApprovalId,
    approver: Approver,
    comment: Option<&str>,
    check: &(dyn Fn(&JobContent) -> ComplianceReport + Sync),
) -> Result<Transition, WorkflowError> {
    let Approvable {
        approval,
        openings,
        report,
        comment,
        self_approved,
    } = approvable(tx, ctx, id, approval_id, approver, comment, check).await?;
    changed(
        repository::decide(
            tx,
            ctx.unit,
            id,
            approval.id,
            ApprovalDecision::Approved,
            CreatedBy::User(approver.user_id),
            comment.as_deref(),
            self_approved,
            ctx.now,
        )
        .await?,
    )?;
    changed(
        repository::set_job_status(
            tx,
            ctx.unit,
            id,
            JobStatus::PendingApproval,
            JobStatus::Open,
            true,
            ctx.now,
        )
        .await?,
    )?;
    crate::talent::rediscovery::on_job_opened(
        tx,
        ctx.unit,
        id,
        crate::talent::rediscovery::Trigger::JobOpened,
        ctx.now,
    )
    .await?;
    ctx.indexing.job(tx, id, IndexingAction::Updated).await?;
    audit(
        tx,
        ctx,
        id,
        AuditEvent::JobApproved {
            approval_id: approval.id,
            headcount: headcount(&openings),
            rules_version: report.rules_version.clone(),
            warning_rule_ids: warning_rule_ids(&report),
            self_approved,
            confirmation: ctx.confirmed,
        },
    )
    .await?;
    finish(tx, ctx.unit, id).await
}

/// What an approval found once every check passed, with the job's rows locked.
struct Approvable {
    approval: JobApproval,
    openings: Vec<Opening>,
    report: ComplianceReport,
    comment: Option<String>,
    self_approved: bool,
}

async fn approvable(
    tx: &mut TenantTx,
    ctx: &Context,
    id: JobId,
    approval_id: JobApprovalId,
    approver: Approver,
    comment: Option<&str>,
    check: &(dyn Fn(&JobContent) -> ComplianceReport + Sync),
) -> Result<Approvable, WorkflowError> {
    let comment = validate_comment(comment, false)?;
    let (job, approval) = lock_current_submission(tx, ctx, id, Some(approval_id)).await?;
    let self_approved = approval.submitted_by == CreatedBy::User(approver.user_id);
    if self_approved && !approver.owner {
        return Err(WorkflowError::SelfApproval);
    }
    let openings = repo::jobs::openings(tx, ctx.unit, &[id]).await?;
    let report = check(&job.content);
    let issues = readiness(&job, &openings, &report);
    if !issues.is_empty() {
        return Err(WorkflowError::NotReady(issues));
    }
    Ok(Approvable {
        approval,
        openings,
        report,
        comment,
        self_approved,
    })
}

/// Every check of [`approve`] or, when `reject`, of [`reject`](self::reject), under the same
/// locks, and no write: what a proposed decision is held to (MCP spec §6.3a).
pub async fn check_decision(
    tx: &mut TenantTx,
    ctx: &Context,
    id: JobId,
    approval_id: JobApprovalId,
    approver: Approver,
    reject: bool,
    comment: Option<&str>,
) -> Result<(), WorkflowError> {
    if reject {
        validate_comment(comment, true)?;
        lock_current_submission(tx, ctx, id, Some(approval_id)).await?;
    } else {
        approvable(
            tx,
            ctx,
            id,
            approval_id,
            approver,
            comment,
            &JobGuardrail::check,
        )
        .await?;
    }
    Ok(())
}

/// `pending_approval` → `draft`, with the approver's comment, which is required.
pub async fn reject(
    tx: &mut TenantTx,
    ctx: &Context,
    id: JobId,
    approval_id: JobApprovalId,
    approver: Approver,
    comment: &str,
) -> Result<Transition, WorkflowError> {
    let comment = validate_comment(Some(comment), true)?;
    let (_, approval) = lock_current_submission(tx, ctx, id, Some(approval_id)).await?;
    changed(
        repository::decide(
            tx,
            ctx.unit,
            id,
            approval.id,
            ApprovalDecision::Rejected,
            CreatedBy::User(approver.user_id),
            comment.as_deref(),
            false,
            ctx.now,
        )
        .await?,
    )?;
    changed(
        repository::set_job_status(
            tx,
            ctx.unit,
            id,
            JobStatus::PendingApproval,
            JobStatus::Draft,
            false,
            ctx.now,
        )
        .await?,
    )?;
    audit(
        tx,
        ctx,
        id,
        AuditEvent::JobRejected {
            approval_id: approval.id,
            confirmation: ctx.confirmed,
        },
    )
    .await?;
    finish(tx, ctx.unit, id).await
}

/// `open` → `draft`: the job stops being public until it is approved again.
pub async fn unpublish(
    tx: &mut TenantTx,
    ctx: &Context,
    id: JobId,
) -> Result<Transition, WorkflowError> {
    let job = lock_job(tx, ctx.unit, id).await?;
    require_status(&job, &[JobStatus::Open])?;
    repository::lock_openings(tx, ctx.unit, id).await?;
    require_no_offer(tx, ctx.unit, id).await?;
    changed(
        repository::set_job_status(
            tx,
            ctx.unit,
            id,
            JobStatus::Open,
            JobStatus::Draft,
            false,
            ctx.now,
        )
        .await?,
    )?;
    ctx.indexing.job(tx, id, IndexingAction::Deleted).await?;
    audit(tx, ctx, id, AuditEvent::JobUnpublished).await?;
    finish(tx, ctx.unit, id).await
}

/// `draft` or `open` → `closed`, which is final: every `open` opening becomes `cancelled`.
pub async fn close(
    tx: &mut TenantTx,
    ctx: &Context,
    id: JobId,
) -> Result<Transition, WorkflowError> {
    let job = lock_job(tx, ctx.unit, id).await?;
    require_status(&job, &[JobStatus::Draft, JobStatus::Open])?;
    repository::lock_openings(tx, ctx.unit, id).await?;
    require_no_offer(tx, ctx.unit, id).await?;
    let cancelled = repository::cancel_open_openings(tx, ctx.unit, id, ctx.now).await?;
    changed(
        repository::set_job_status(
            tx,
            ctx.unit,
            id,
            job.status,
            JobStatus::Closed,
            false,
            ctx.now,
        )
        .await?,
    )?;
    // A draft has no page: if it had one, its unpublishing already said so.
    if job.status == JobStatus::Open {
        ctx.indexing.job(tx, id, IndexingAction::Deleted).await?;
    }
    audit(
        tx,
        ctx,
        id,
        AuditEvent::JobClosed {
            previous_status: job.status,
            cancelled_openings: u32::try_from(cancelled).unwrap_or(u32::MAX),
        },
    )
    .await?;
    finish(tx, ctx.unit, id).await
}

/// The approver's comment, trimmed: 1 to 1,000 characters, and required to reject.
fn validate_comment(
    comment: Option<&str>,
    required: bool,
) -> Result<Option<String>, WorkflowError> {
    let issue = |code: &'static str, message: &'static str| {
        WorkflowError::Invalid(vec![JobIssue {
            pointer: "/comment".to_owned(),
            code,
            message,
        }])
    };
    let Some(comment) = comment else {
        return if required {
            Err(issue("comment.required", "A rejection needs a comment."))
        } else {
            Ok(None)
        };
    };
    let comment = comment.trim();
    if comment.is_empty() {
        return if required {
            Err(issue("comment.required", "A rejection needs a comment."))
        } else {
            Ok(None)
        };
    }
    if comment.chars().count() > MAX_COMMENT_CHARS {
        return Err(issue(
            "comment.too_long",
            "The comment is longer than 1,000 characters.",
        ));
    }
    if comment.chars().any(|c| c.is_control() && c != '\n') {
        return Err(issue(
            "comment.control_characters",
            "The comment holds control characters.",
        ));
    }
    Ok(Some(comment.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use OpeningStatus::{Cancelled, Filled, Open};

    #[test]
    fn a_job_follows_its_openings() {
        use JobStatus as J;
        assert_eq!(status_after_openings(J::Open, &[Open, Filled]), J::Open);
        assert_eq!(
            status_after_openings(J::Open, &[Filled, Cancelled]),
            J::Filled
        );
        assert_eq!(status_after_openings(J::Open, &[Cancelled]), J::Closed);
        assert_eq!(status_after_openings(J::Filled, &[Open, Filled]), J::Open);
        assert_eq!(status_after_openings(J::Filled, &[Filled]), J::Filled);
        // Only an open or filled job follows its openings; closed is final.
        for status in [J::Draft, J::PendingApproval, J::Closed] {
            for set in [&[Open][..], &[Filled], &[Cancelled], &[]] {
                assert_eq!(status_after_openings(status, set), status);
            }
        }
    }

    #[test]
    fn comments_are_trimmed_bounded_and_required_to_reject() {
        assert_eq!(validate_comment(None, false).unwrap(), None);
        assert_eq!(validate_comment(Some("  "), false).unwrap(), None);
        assert_eq!(
            validate_comment(Some(" ok "), false).unwrap().as_deref(),
            Some("ok")
        );
        assert!(validate_comment(None, true).is_err());
        assert!(validate_comment(Some(" \n "), true).is_err());
        assert!(validate_comment(Some(&"a".repeat(1_001)), false).is_err());
        assert!(validate_comment(Some(&"a".repeat(1_000)), false).is_ok());
        assert!(validate_comment(Some("a\u{0}b"), false).is_err());
    }
}
