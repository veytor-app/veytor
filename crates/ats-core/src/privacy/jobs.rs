//! The privacy jobs on the Underway queue (consent and privacy spec §7.6, §7.8; ADR 0004 §7), and
//! the scheduled object deletions (offers and onboarding spec §7.17).
//!
//! They live in `ats-core` because erasure enqueues [`DELETE_OBJECTS_JOB`] inside its own
//! transaction; `ats-workers` starts them and schedules [`RETENTION_SWEEP_JOB`] and
//! [`ENQUEUE_DUE_DELETIONS_JOB`]. Every payload holds IDs only, and every step error has fixed
//! text (Underway logs it with its `Display`).

use std::sync::{Arc, OnceLock, Weak};

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use underway::{Job, To};
use uuid::Uuid;

use crate::ai::Clock;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::privacy::erasure::Erasure;
use crate::privacy::{key_notices, notice, sweep};
use crate::repo;
use crate::repo::object_deletions::{Claimant, DueClock};
use crate::storage::ObjectStore;
use crate::tenancy::{TenantScope, TenantTx};

/// Delivers one fenced candidate privacy notice attempt.
pub const DELIVER_NOTICE_JOB: &str = "privacy.deliver_notice";

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DeliverNotice {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub candidate_id: Uuid,
    pub attempt_id: Uuid,
}

pub type DeliverNoticeJob = Job<DeliverNotice, ()>;

/// Registers the durable queue used by candidate writes.
pub async fn deliver_notice_job(
    dispatcher: notice::Dispatcher,
) -> Result<DeliverNoticeJob, underway::job::Error> {
    let pool = dispatcher.pool.clone();
    Job::builder()
        .step(move |_cx, input: DeliverNotice| {
            let dispatcher = dispatcher.clone();
            async move {
                dispatcher
                    .dispatch(
                        OrganizationId::from_uuid(input.organization_id),
                        BusinessUnitId::from_uuid(input.business_unit_id),
                        CandidateId::from_uuid(input.candidate_id),
                        Some(input.attempt_id),
                        None,
                    )
                    .await
                    .map_err(|_| {
                        underway::task::Error::Retryable(
                            "dispatching the privacy notice failed".to_owned(),
                        )
                    })?;
                To::done()
            }
        })
        .name(DELIVER_NOTICE_JOB)
        .pool(pool)
        .build()
        .await
}

/// Records the task in the same transaction that created its attempt.
pub async fn enqueue_notice(
    job: &DeliverNoticeJob,
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    attempt: Uuid,
) -> Result<(), DbError> {
    let input = DeliverNotice {
        organization_id: tx.organization_id().as_uuid(),
        business_unit_id: unit.as_uuid(),
        candidate_id: candidate.as_uuid(),
        attempt_id: attempt,
    };
    job.enqueue_using(tx.conn(), &input)
        .await
        .map_err(|error| DbError::Query(Box::new(error)))?;
    Ok(())
}

/// Deletes the stored objects an erasure queued in `object_deletions`.
pub const DELETE_OBJECTS_JOB: &str = "privacy.delete_objects";
/// Sweeps one organization: consent expiry, scheduled erasures, retention, the outbox.
pub const SWEEP_ORGANIZATION_JOB: &str = "privacy.sweep_organization";
/// Recovers the audit outcomes of an organization's contact-key emails.
pub const RECOVER_KEY_NOTICES_JOB: &str = "privacy.recover_key_notices";
/// The daily job that enqueues organization sweeps and contact-key audit recovery.
pub const RETENTION_SWEEP_JOB: &str = "privacy.retention_sweep";
/// When [`RETENTION_SWEEP_JOB`] runs unless `RETENTION_SWEEP_SCHEDULE` says otherwise: 03:00 UTC.
pub const DEFAULT_RETENTION_SWEEP_SCHEDULE: &str = "0 3 * * *";

/// Deletes one organization's due rows of `object_deletions`, whatever queued them.
pub const DELETE_DUE_OBJECTS_JOB: &str = "storage.delete_due_objects";
/// The job that enqueues one [`DELETE_DUE_OBJECTS_JOB`] per organization with a due row.
pub const ENQUEUE_DUE_DELETIONS_JOB: &str = "storage.enqueue_due_deletions";
/// When [`ENQUEUE_DUE_DELETIONS_JOB`] runs: every five minutes, in UTC.
pub const ENQUEUE_DUE_DELETIONS_SCHEDULE: &str = "0 */5 * * * *[UTC]";
/// The most due rows [`delete_due_objects`] reads at once.
pub const DUE_DELETION_BATCH: i64 = 100;

/// Input of [`DELETE_OBJECTS_JOB`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteObjects {
    pub organization_id: Uuid,
    pub erasure_request_id: Uuid,
}

/// Input of [`SWEEP_ORGANIZATION_JOB`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepOrganization {
    pub organization_id: Uuid,
}

/// Input of [`RECOVER_KEY_NOTICES_JOB`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverKeyNotices {
    pub organization_id: Uuid,
}

/// Input of [`DELETE_DUE_OBJECTS_JOB`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteDueObjects {
    pub organization_id: Uuid,
}

/// Input of [`ENQUEUE_DUE_DELETIONS_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnqueueDueDeletions {}

/// Input of [`RETENTION_SWEEP_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionSweep {}

pub type DeleteObjectsJob = Job<DeleteObjects, ()>;
pub type SweepOrganizationJob = Job<SweepOrganization, ()>;
pub type RetentionSweepJob = Job<RetentionSweep, ()>;
pub type RecoverKeyNoticesJob = Job<RecoverKeyNotices, ()>;
pub type DeleteDueObjectsJob = Job<DeleteDueObjects, ()>;
pub type EnqueueDueDeletionsJob = Job<EnqueueDueDeletions, ()>;

/// Why a privacy job step failed. The task is retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PrivacyJobFailed {
    #[error("the database failed while deleting erased objects")]
    DeletionDatabase,
    #[error("an erased object could not be deleted from object storage")]
    ObjectStore,
    #[error("erased objects wait for deletion and object storage is not configured")]
    StorageNotConfigured,
    #[error("sweeping an organization failed")]
    Sweep,
    #[error("sweeping an organization skipped a candidate whose erasure failed")]
    CandidatesSkipped,
    #[error("recording the daily privacy sweep cutoff failed")]
    DispatchCutoff,
    #[error("listing the organizations with due privacy work failed")]
    OrganizationsDue,
    #[error("enqueueing an organization sweep failed")]
    Enqueue,
    #[error("the database failed while deleting due objects")]
    DueDeletionDatabase,
    #[error("a due object could not be deleted from object storage")]
    DueObjectStore,
    #[error("due objects wait for deletion and object storage is not configured")]
    DueStorageNotConfigured,
    #[error("listing the organizations with due object deletions failed")]
    DeletionsDue,
    #[error("enqueueing an organization's due object deletions failed")]
    EnqueueDueDeletions,
}

/// Deletes every object `input`'s erasure still has queued and that is due on the database clock,
/// then settles the associations for that key and deadline; a missing object counts as deleted.
/// Returns how many objects were deleted.
/// Without a `store`, succeeds only when nothing is due.
///
/// An object that cannot be deleted never keeps the others: its row records the failed attempt
/// and waits for its next one ([`repo::object_deletions::record_failure`]), and the run goes on
/// with the later rows. The run then fails, so the job is retried. A waiting row is left alone,
/// so a run that finds only waiting rows succeeds and the due run makes their next attempt.
///
/// Both deletion paths claim the intent and its object ([`delete_claimed`]). An intent another
/// worker already finished, or whose object another worker is deleting, is skipped.
pub async fn delete_objects(
    pool: &PgPool,
    store: Option<&dyn ObjectStore>,
    input: DeleteObjects,
) -> Result<u64, PrivacyJobFailed> {
    let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
    let database = |_: DbError| PrivacyJobFailed::DeletionDatabase;
    let mut tx = TenantTx::begin(pool, &scope).await.map_err(database)?;
    let pending = repo::object_deletions::pending(&mut tx, input.erasure_request_id)
        .await
        .map_err(database)?;
    tx.commit().await.map_err(database)?;
    if pending.is_empty() {
        return Ok(0);
    }
    let store = store.ok_or(PrivacyJobFailed::StorageNotConfigured)?;
    let mut deleted = 0;
    let mut failed = false;
    for deletion in pending {
        match delete_claimed(pool, &scope, store, deletion.id, Claimant::ErasureJob)
            .await
            .map_err(database)?
        {
            Attempt::Deleted => deleted += 1,
            Attempt::Skipped => {}
            Attempt::Failed => failed = true,
        }
    }
    if failed {
        Err(PrivacyJobFailed::ObjectStore)
    } else {
        Ok(deleted)
    }
}

/// What one claimed deletion came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attempt {
    /// The object and its associations for the claimed deadline are gone.
    Deleted,
    /// The row was not claimed: another deleter holds or finished it, or it is no longer due.
    Skipped,
    /// The object could not be deleted; the row stays.
    Failed,
}

/// Claims the object and row `id` ([`repo::object_deletions::claim`]), deletes the object, then
/// settles all associations for that key and deadline in the same transaction. Both worker
/// paths use this claim, so separate intents for one object cannot delete concurrently.
/// A stale reader skips a settled intent, leaving a replacement at its key for a later intent.
///
/// When the object fails to delete, the failed attempt is recorded on the row
/// ([`repo::object_deletions::record_failure`]), on the claimant's clock.
async fn delete_claimed(
    pool: &PgPool,
    scope: &TenantScope,
    store: &dyn ObjectStore,
    id: Uuid,
    claimant: Claimant<'_>,
) -> Result<Attempt, DbError> {
    let mut tx = TenantTx::begin(pool, scope).await?;
    let Some(deletion) = repo::object_deletions::claim(&mut tx, id, claimant).await? else {
        return Ok(Attempt::Skipped);
    };
    match store.delete_permanently(&deletion.object_key).await {
        Ok(_) => {
            repo::object_deletions::settle_deadline(&mut tx, deletion.id).await?;
            tx.commit().await?;
            Ok(Attempt::Deleted)
        }
        Err(error) => {
            tracing::warn!(
                deletion_id = %deletion.id,
                error = error.kind(),
                "a queued object could not be deleted; its row waits for its next attempt"
            );
            let clock = match claimant {
                Claimant::DueRun(clock) => clock,
                Claimant::ErasureJob => &DueClock::Database,
            };
            repo::object_deletions::record_failure(&mut tx, &deletion, clock).await?;
            tx.commit().await?;
            Ok(Attempt::Failed)
        }
    }
}

/// Builds [`DELETE_OBJECTS_JOB`] on `pool`, deleting from `store`. Erasure builds its own copy
/// without a store to enqueue with; only the workers run the job.
pub async fn delete_objects_job(
    pool: PgPool,
    store: Option<Arc<dyn ObjectStore>>,
) -> Result<DeleteObjectsJob, underway::job::Error> {
    let step_pool = pool.clone();
    Job::builder()
        .step(move |_cx, input: DeleteObjects| {
            let (pool, store) = (step_pool.clone(), store.clone());
            async move {
                delete_objects(&pool, store.as_deref(), input)
                    .await
                    .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                To::done()
            }
        })
        .name(DELETE_OBJECTS_JOB)
        .pool(pool)
        .build()
        .await
}

/// Sweep only work eligible at dispatch. Underway keeps the job ID across attempts.
///
/// A skipped candidate fails the task after all other work is done, so a brief error gets a retry
/// within Underway's attempts instead of waiting for the next daily sweep. The retry after a skip
/// leaves both notice sweeps out: they are done, and each run uses a phone notice attempt.
/// Tasks queued before the cutoff column existed use their original enqueue time.
pub async fn sweep_organization_job(
    erasure: Erasure,
    clock: Arc<dyn Clock>,
    dispatcher: Option<notice::Dispatcher>,
    phone_notices: Option<crate::identity::notice::NoticeLane>,
) -> Result<SweepOrganizationJob, underway::job::Error> {
    let pool = erasure.pool().clone();
    let step_pool = pool.clone();
    Job::builder()
        .step(move |mut cx, input: SweepOrganization| {
            let (erasure, clock, dispatcher) = (erasure.clone(), clock.clone(), dispatcher.clone());
            let (pool, phone_notices) = (step_pool.clone(), phone_notices.clone());
            async move {
                let organization = OrganizationId::from_uuid(input.organization_id);
                let failed = || underway::task::Error::Retryable(PrivacyJobFailed::Sweep.to_string());
                let task = *underway::worker::current_task_id().ok_or_else(failed)?;
                let micros: i64 = sqlx::query_scalar(
                    "SELECT COALESCE(sweep_cutoff_us, (extract(epoch FROM created_at) * 1000000)::bigint)
                     FROM underway.task WHERE task_queue_name = 'privacy.sweep_organization'
                       AND id = $1
                       AND input -> 'step_input' ->> 'organization_id' = $2",
                )
                .bind(task)
                .bind(input.organization_id.to_string())
                .fetch_one(&mut *cx.tx)
                .await
                .map_err(|_| failed())?;
                let cutoff = jiff::Timestamp::from_microsecond(micros).map_err(|_| failed())?;
                // A skip is reported only after both notice sweeps succeeded.
                let notices_swept: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM underway.task_attempt
                     WHERE task_queue_name = $1 AND task_id = $2 AND state = 'failed'
                       AND error_message = $3)",
                )
                .bind(SWEEP_ORGANIZATION_JOB)
                .bind(task)
                .bind(PrivacyJobFailed::CandidatesSkipped.to_string())
                .fetch_one(&mut *cx.tx)
                .await
                .map_err(|_| failed())?;
                let now = clock.now();
                let report = sweep::sweep_dispatched(&erasure, organization, cutoff.min(now), now)
                    .await
                    .map_err(|_| failed())?;
                if let Some(dispatcher) = dispatcher.filter(|_| !notices_swept) {
                    notice::sweep(&dispatcher, organization)
                        .await
                        .map_err(|_| {
                            underway::task::Error::Retryable(
                                "sweeping privacy notices failed".to_owned(),
                            )
                        })?;
                }
                if let Some(lane) = phone_notices.filter(|_| !notices_swept) {
                    crate::identity::notice::sweep_organization(&pool, &lane, organization)
                        .await
                        .map_err(|_| {
                            underway::task::Error::Retryable(
                                "sweeping phone privacy notices failed".to_owned(),
                            )
                        })?;
                }
                if report.skipped_candidates > 0 {
                    return Err(underway::task::Error::Retryable(
                        PrivacyJobFailed::CandidatesSkipped.to_string(),
                    ));
                }
                To::done()
            }
        })
        .name(SWEEP_ORGANIZATION_JOB)
        .pool(pool)
        .build()
        .await
}

/// Builds the worker that recovers contact-key audit outcomes without an email sender.
pub async fn recover_key_notices_job(
    pool: PgPool,
    clock: Arc<dyn Clock>,
) -> Result<Arc<RecoverKeyNoticesJob>, underway::job::Error> {
    let step_pool = pool.clone();
    // A continuation enqueues on this same job. The weak reference avoids a cycle.
    let job_ref = Arc::new(OnceLock::<Weak<RecoverKeyNoticesJob>>::new());
    let continuation = job_ref.clone();
    let job = Arc::new(
        Job::builder()
            .step(move |_cx, input: RecoverKeyNotices| {
                let (pool, clock, continuation) =
                    (step_pool.clone(), clock.clone(), continuation.clone());
                async move {
                    let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
                    let full_batch = key_notices::recover_batch(&pool, &scope, clock.now())
                        .await
                        .map_err(|_| {
                            underway::task::Error::Retryable(
                                "recovering contact-key notice audits failed".to_owned(),
                            )
                        })?;
                    if full_batch {
                        let enqueue_failed = || {
                            underway::task::Error::Retryable(
                                "enqueueing contact-key notice audit recovery failed".to_owned(),
                            )
                        };
                        let job = continuation
                            .get()
                            .and_then(Weak::upgrade)
                            .ok_or_else(enqueue_failed)?;
                        job.enqueue(&input).await.map_err(|_| enqueue_failed())?;
                    }
                    To::done()
                }
            })
            .name(RECOVER_KEY_NOTICES_JOB)
            .pool(pool)
            .build()
            .await?,
    );
    job_ref
        .set(Arc::downgrade(&job))
        .expect("new job reference");
    Ok(job)
}

/// Builds the daily job. Statutory work and audit recovery select and enqueue their organizations
/// independently so a failure scheduling either queue does not skip the other one.
pub async fn retention_sweep_job(
    pool: PgPool,
    sweep: SweepOrganizationJob,
    recover_key_notices: Arc<RecoverKeyNoticesJob>,
    clock: Arc<dyn Clock>,
) -> Result<RetentionSweepJob, underway::job::Error> {
    let step_pool = pool.clone();
    Job::builder()
        .step(move |_cx, RetentionSweep {}| {
            let (pool, sweep, clock) = (step_pool.clone(), sweep.clone(), clock.clone());
            let recovery = recover_key_notices.clone();
            async move {
                let sweep_result = dispatch_sweeps(&pool, &sweep, clock.as_ref()).await;
                let recovery_result =
                    enqueue_due_key_notice_audits(&pool, &recovery, clock.as_ref()).await;
                sweep_result
                    .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                recovery_result?;
                To::done()
            }
        })
        .name(RETENTION_SWEEP_JOB)
        .pool(pool)
        .build()
        .await
}

async fn enqueue_due_key_notice_audits(
    pool: &PgPool,
    recovery: &RecoverKeyNoticesJob,
    clock: &dyn Clock,
) -> underway::task::Result<()> {
    let due = key_notices::organizations_due(pool, clock.now())
        .await
        .map_err(|_| {
            underway::task::Error::Retryable(
                "listing organizations with due contact-key notice audits failed".to_owned(),
            )
        })?;
    for organization_id in due {
        recovery
            .enqueue(&RecoverKeyNotices { organization_id })
            .await
            .map_err(|_| {
                underway::task::Error::Retryable(
                    "enqueueing contact-key notice audit recovery failed".to_owned(),
                )
            })?;
    }
    Ok(())
}

// Commit the cutoff independently of the step transaction before any child can commit.
// A subsequent recovery failure rolls back the step but must never advance eligibility.
async fn dispatch_sweeps(
    pool: &PgPool,
    sweep: &SweepOrganizationJob,
    clock: &dyn Clock,
) -> Result<usize, PrivacyJobFailed> {
    let task = underway::worker::current_task_id().ok_or(PrivacyJobFailed::DispatchCutoff)?;
    let micros: i64 = sqlx::query_scalar(
        "UPDATE underway.task SET sweep_cutoff_us = COALESCE(sweep_cutoff_us, $1)
         WHERE task_queue_name = $2 AND id = $3 RETURNING sweep_cutoff_us",
    )
    .bind(clock.now().as_microsecond())
    .bind(RETENTION_SWEEP_JOB)
    .bind(*task)
    .fetch_one(pool)
    .await
    .map_err(|_| PrivacyJobFailed::DispatchCutoff)?;
    let cutoff =
        jiff::Timestamp::from_microsecond(micros).map_err(|_| PrivacyJobFailed::DispatchCutoff)?;
    enqueue_sweeps_at(pool, sweep, cutoff).await
}

/// Enqueues one organization job per due tenant for a standalone dispatch.
pub async fn enqueue_due_sweeps(
    pool: &PgPool,
    sweep: &SweepOrganizationJob,
    clock: &dyn Clock,
) -> Result<usize, PrivacyJobFailed> {
    enqueue_sweeps_at(pool, sweep, clock.now()).await
}

async fn enqueue_sweeps_at(
    pool: &PgPool,
    sweep: &SweepOrganizationJob,
    cutoff: jiff::Timestamp,
) -> Result<usize, PrivacyJobFailed> {
    let due = sweep::organizations_due(pool, cutoff)
        .await
        .map_err(|_| PrivacyJobFailed::OrganizationsDue)?;
    for organization in &due {
        // Transaction-local metadata stamps the new task without changing the ID-only input
        // or leaking the cutoff to the next user of this pooled connection.
        let mut tx = pool.begin().await.map_err(|_| PrivacyJobFailed::Enqueue)?;
        sqlx::query("SELECT set_config('veytor.sweep_cutoff_us', $1, true)")
            .bind(cutoff.as_microsecond().to_string())
            .execute(&mut *tx)
            .await
            .map_err(|_| PrivacyJobFailed::Enqueue)?;
        sweep
            .enqueue_using(
                &mut *tx,
                &SweepOrganization {
                    organization_id: organization.as_uuid(),
                },
            )
            .await
            .map_err(|_| PrivacyJobFailed::Enqueue)?;
        tx.commit().await.map_err(|_| PrivacyJobFailed::Enqueue)?;
    }
    Ok(due.len())
}

/// Deletes `input`'s organization's rows that are due on `clock`, oldest first (spec §7.17): every
/// version of each object ([`ObjectStore::delete_permanently`]; a missing object counts as done),
/// then settles every association for the key and deadline. A crash repeats a deletion and
/// never loses one. A row not yet due is never read. Returns how many objects were deleted.
/// Without a `store`, succeeds only when nothing is due.
///
/// Each intent and its object are claimed before deletion ([`delete_claimed`]). Held or completed
/// intents are skipped, and the run advances even if a whole page was skipped.
///
/// One object that fails to delete never stops the others: its row stays, records the failed
/// attempt and waits for its next one ([`repo::object_deletions::record_failure`]), and the run
/// goes on with the later rows. The run then fails, so the job is retried.
pub async fn delete_due_objects(
    pool: &PgPool,
    store: Option<&dyn ObjectStore>,
    clock: &DueClock,
    input: DeleteDueObjects,
) -> Result<u64, PrivacyJobFailed> {
    let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
    let database = |_: DbError| PrivacyJobFailed::DueDeletionDatabase;
    let mut deleted = 0;
    let mut failed = false;
    // Due time, creation time, and ID are stable even when a retry becomes eligible mid-run.
    let mut after = None;
    loop {
        let mut tx = TenantTx::begin(pool, &scope).await.map_err(database)?;
        let mut due =
            repo::object_deletions::due(&mut tx, clock, after.as_ref(), DUE_DELETION_BATCH)
                .await
                .map_err(database)?;
        tx.commit().await.map_err(database)?;
        if due.is_empty() {
            break;
        }
        let store = store.ok_or(PrivacyJobFailed::DueStorageNotConfigured)?;
        for deletion in &due {
            match delete_claimed(pool, &scope, store, deletion.id, Claimant::DueRun(clock))
                .await
                .map_err(database)?
            {
                Attempt::Deleted => deleted += 1,
                Attempt::Skipped => {}
                Attempt::Failed => failed = true,
            }
        }
        after = due.pop();
    }
    if failed {
        Err(PrivacyJobFailed::DueObjectStore)
    } else {
        Ok(deleted)
    }
}

/// Builds [`DELETE_DUE_OBJECTS_JOB`] on `pool`, deleting from `store` the rows due on `clock`.
pub async fn delete_due_objects_job(
    pool: PgPool,
    store: Option<Arc<dyn ObjectStore>>,
    clock: DueClock,
) -> Result<DeleteDueObjectsJob, underway::job::Error> {
    let step_pool = pool.clone();
    Job::builder()
        .step(move |_cx, input: DeleteDueObjects| {
            let (pool, store, clock) = (step_pool.clone(), store.clone(), clock.clone());
            async move {
                delete_due_objects(&pool, store.as_deref(), &clock, input)
                    .await
                    .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                To::done()
            }
        })
        .name(DELETE_DUE_OBJECTS_JOB)
        .pool(pool)
        .build()
        .await
}

/// Builds [`ENQUEUE_DUE_DELETIONS_JOB`]: enqueues one `deletions` job per organization with a row
/// due on `clock`, so one organization's failure never blocks another.
pub async fn enqueue_due_deletions_job(
    pool: PgPool,
    deletions: DeleteDueObjectsJob,
    clock: DueClock,
) -> Result<EnqueueDueDeletionsJob, underway::job::Error> {
    let step_pool = pool.clone();
    Job::builder()
        .step(move |_cx, EnqueueDueDeletions {}| {
            let (pool, deletions, clock) = (step_pool.clone(), deletions.clone(), clock.clone());
            async move {
                enqueue_due_deletions(&pool, &deletions, &clock)
                    .await
                    .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                To::done()
            }
        })
        .name(ENQUEUE_DUE_DELETIONS_JOB)
        .pool(pool)
        .build()
        .await
}

/// Enqueues one `deletions` job per organization with a row due on `clock`. Returns how many.
pub async fn enqueue_due_deletions(
    pool: &PgPool,
    deletions: &DeleteDueObjectsJob,
    clock: &DueClock,
) -> Result<usize, PrivacyJobFailed> {
    let due = sweep::organizations_with_due_deletions(pool, clock)
        .await
        .map_err(|_| PrivacyJobFailed::DeletionsDue)?;
    for organization in &due {
        deletions
            .enqueue(&DeleteDueObjects {
                organization_id: organization.as_uuid(),
            })
            .await
            .map_err(|_| PrivacyJobFailed::EnqueueDueDeletions)?;
    }
    Ok(due.len())
}
