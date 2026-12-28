//! Openings and the filled state (job requisitions spec §7.5; ADR 0005 §1): `fill`, `cancel`,
//! and `reopen` change one opening, and the job follows its openings in the same transaction
//! ([`super::status_after_openings`]). `fill` is the function ATS-015 calls when an
//! offer is accepted.
//!
//! Like every transition, each one locks the job's row first, then the job's openings in `id`
//! order, and writes with the expected status in its `WHERE` clause.

use crate::ids::{JobId, JobOpeningId};
use crate::jobs::indexing::IndexingAction;
use crate::jobs::{JobStatus, OpeningStatus};
use crate::privacy::audit::AuditEvent;
use crate::tenancy::TenantTx;

use super::{
    Context, Transition, WorkflowError, audit, changed, finish, lock_job, repository,
    status_after_openings,
};

/// One of the three operations on an opening.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Fill,
    Cancel,
    Reopen,
}

impl Operation {
    /// The opening's status the operation starts from.
    fn from(self) -> OpeningStatus {
        match self {
            Self::Fill | Self::Cancel => OpeningStatus::Open,
            Self::Reopen => OpeningStatus::Filled,
        }
    }

    fn to(self) -> OpeningStatus {
        match self {
            Self::Fill => OpeningStatus::Filled,
            Self::Cancel => OpeningStatus::Cancelled,
            Self::Reopen => OpeningStatus::Open,
        }
    }

    /// The job statuses the operation is allowed in.
    fn job_statuses(self) -> &'static [JobStatus] {
        match self {
            Self::Fill | Self::Cancel => &[JobStatus::Open],
            Self::Reopen => &[JobStatus::Open, JobStatus::Filled],
        }
    }

    fn event(self, opening_id: JobOpeningId) -> AuditEvent {
        match self {
            Self::Fill => AuditEvent::JobOpeningFilled { opening_id },
            Self::Cancel => AuditEvent::JobOpeningCancelled { opening_id },
            Self::Reopen => AuditEvent::JobOpeningReopened { opening_id },
        }
    }
}

/// An `open` opening → `filled`, only while the job is `open`. When it was the job's last open
/// opening, the job becomes `filled` (with `filled_at`).
pub async fn fill(
    tx: &mut TenantTx,
    ctx: &Context,
    job: JobId,
    opening: JobOpeningId,
) -> Result<Transition, WorkflowError> {
    change(tx, ctx, job, opening, Operation::Fill).await
}

/// An `open` opening → `cancelled`, only while the job is `open`. A job left without an open
/// opening becomes `filled` when another opening is filled, else `closed`.
pub async fn cancel(
    tx: &mut TenantTx,
    ctx: &Context,
    job: JobId,
    opening: JobOpeningId,
) -> Result<Transition, WorkflowError> {
    change(tx, ctx, job, opening, Operation::Cancel).await
}

/// A `filled` opening → `open` (a hire that fell through), while the job is `open` or `filled`.
/// A `filled` job becomes `open` again and its `filled_at` is cleared; its headcount was
/// already approved.
pub async fn reopen(
    tx: &mut TenantTx,
    ctx: &Context,
    job: JobId,
    opening: JobOpeningId,
) -> Result<Transition, WorkflowError> {
    change(tx, ctx, job, opening, Operation::Reopen).await
}

/// Takes the job and opening locks of a change ahead of it, for a caller that reads its clock
/// after its last lock.
pub(crate) async fn lock(
    tx: &mut TenantTx,
    unit: crate::ids::BusinessUnitId,
    id: JobId,
) -> Result<(), WorkflowError> {
    lock_job(tx, unit, id).await?;
    repository::lock_openings(tx, unit, id).await?;
    Ok(())
}

async fn change(
    tx: &mut TenantTx,
    ctx: &Context,
    id: JobId,
    opening_id: JobOpeningId,
    operation: Operation,
) -> Result<Transition, WorkflowError> {
    let job = lock_job(tx, ctx.unit, id).await?;
    let mut openings = repository::lock_openings(tx, ctx.unit, id).await?;
    // A live offer holds its opening until it is withdrawn or declined (offers spec §7.14).
    let held = matches!(operation, Operation::Fill | Operation::Cancel)
        && crate::offers::holds_opening(tx, ctx.unit, id, Some(opening_id)).await?;
    let opening = openings
        .iter_mut()
        .find(|o| o.id == opening_id)
        .ok_or(WorkflowError::NotFound)?;
    if !operation.job_statuses().contains(&job.status) {
        return Err(WorkflowError::JobState(job.status));
    }
    if opening.status != operation.from() {
        return Err(WorkflowError::OpeningState(opening.status));
    }
    if held {
        return Err(WorkflowError::OfferHoldsOpening);
    }
    changed(
        repository::set_opening_status(
            tx,
            ctx.unit,
            id,
            opening_id,
            operation.from(),
            operation.to(),
            ctx.now,
        )
        .await?,
    )?;
    opening.status = operation.to();
    let statuses: Vec<OpeningStatus> = openings.iter().map(|o| o.status).collect();
    let next = status_after_openings(job.status, &statuses);
    if next != job.status {
        changed(
            repository::set_job_status(tx, ctx.unit, id, job.status, next, false, ctx.now).await?,
        )?;
    }
    if next == JobStatus::Open && job.status != JobStatus::Open {
        let trigger = crate::talent::rediscovery::Trigger::JobReopened;
        crate::talent::rediscovery::on_job_opened(tx, ctx.unit, id, trigger, ctx.now).await?;
    }
    if next != job.status {
        let action = if next == JobStatus::Open {
            IndexingAction::Updated
        } else {
            IndexingAction::Deleted
        };
        ctx.indexing.job(tx, id, action).await?;
    }
    audit(tx, ctx, id, operation.event(opening_id)).await?;
    match next {
        JobStatus::Filled if job.status != JobStatus::Filled => {
            audit(tx, ctx, id, AuditEvent::JobFilled).await?;
        }
        JobStatus::Closed if job.status != JobStatus::Closed => {
            audit(
                tx,
                ctx,
                id,
                AuditEvent::JobClosed {
                    previous_status: job.status,
                    cancelled_openings: 0,
                },
            )
            .await?;
        }
        _ => {}
    }
    finish(tx, ctx.unit, id).await
}
