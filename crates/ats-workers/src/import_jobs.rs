//! The importer's jobs on the queue (ADR 0024 A1). The job logic is [`ats_core::imports::jobs`];
//! the API enqueues the work itself, in the transaction that changes the batch.

use std::sync::Arc;

use ats_core::ai::Clock;
use ats_core::imports::jobs::{self, DRY_RUN_QUEUE, DryRun, INSPECT_QUEUE, ImportJob, SWEEP_JOB};
use ats_core::storage::ObjectStore;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use underway::{Job, To, ZonedSchedule};

use crate::WorkerError;
use crate::supervisor::Supervisor;

/// When the sweep runs: every 5 minutes.
pub const SWEEP_SCHEDULE: &str = "0 */5 * * * *[UTC]";

/// The tasks of each import queue one process runs at a time: a task holds a whole file in
/// memory (ADR 0024 A4).
const CONCURRENCY: usize = 1;

/// Input of [`SWEEP_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sweep {}

/// The inspection, when storage is configured: without it no upload is accepted.
pub(crate) async fn add_inspect(
    supervisor: &mut Supervisor,
    pool: PgPool,
    store: Arc<dyn ObjectStore>,
    clock: Arc<dyn Clock>,
) -> Result<(), WorkerError> {
    let worker_pool = pool.clone();
    let job = Job::builder()
        .step(move |_, input: ImportJob| {
            let pool = worker_pool.clone();
            let store = store.clone();
            let now = clock.now();
            async move {
                // The step error is logged, so it is fixed text.
                jobs::inspect(&pool, store, input, now)
                    .await
                    .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                To::done()
            }
        })
        .name(INSPECT_QUEUE)
        .pool(pool)
        .build()
        .await?;
    supervisor.add_capped(INSPECT_QUEUE, &job, CONCURRENCY);
    Ok(())
}

/// The preview, which reads the stored file.
pub(crate) async fn add_dry_run(
    supervisor: &mut Supervisor,
    pool: PgPool,
    context: DryRun,
    clock: Arc<dyn Clock>,
) -> Result<(), WorkerError> {
    let worker_pool = pool.clone();
    let job = Job::builder()
        .step(move |_, input: ImportJob| {
            let pool = worker_pool.clone();
            let context = context.clone();
            let now = clock.now();
            async move {
                jobs::dry_run(&pool, context, input, now)
                    .await
                    .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                To::done()
            }
        })
        .name(DRY_RUN_QUEUE)
        .pool(pool)
        .build()
        .await?;
    supervisor.add_capped(DRY_RUN_QUEUE, &job, CONCURRENCY);
    Ok(())
}

pub(crate) async fn add_sweep(
    supervisor: &mut Supervisor,
    pool: PgPool,
    clock: Arc<dyn Clock>,
) -> Result<(), WorkerError> {
    let worker_pool = pool.clone();
    let job = Job::builder()
        .step(move |_, Sweep {}| {
            let pool = worker_pool.clone();
            let now = clock.now();
            async move {
                jobs::sweep(&pool, now).await.map_err(|_| {
                    underway::task::Error::Retryable("sweeping imports failed".into())
                })?;
                To::done()
            }
        })
        .name(SWEEP_JOB)
        .pool(pool)
        .build()
        .await?;
    let schedule: ZonedSchedule = SWEEP_SCHEDULE.parse().map_err(|_| WorkerError::Schedule)?;
    job.schedule(&schedule, &Sweep {}).await?;
    supervisor.add(SWEEP_JOB, &job);
    Ok(())
}
