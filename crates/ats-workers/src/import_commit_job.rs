//! `imports.commit` on the queue (ADR 0024 A1). The job logic is
//! [`ats_core::imports::commit`]; the confirmation enqueues the first run in its own
//! transaction, and each run enqueues its continuation.

use std::sync::Arc;

use ats_core::imports::commit::{self, COMMIT_QUEUE, CommitJob, CommitSettings};
use sqlx::PgPool;
use underway::{Job, To};

use crate::WorkerError;
use crate::supervisor::Supervisor;

/// The commits one process runs at a time.
const CONCURRENCY: usize = 1;

pub(crate) async fn add(
    supervisor: &mut Supervisor,
    pool: PgPool,
    settings: CommitSettings,
) -> Result<(), WorkerError> {
    let worker_pool = pool.clone();
    let settings = Arc::new(settings);
    let job = Job::builder()
        .step(move |_, input: CommitJob| {
            let pool = worker_pool.clone();
            let settings = settings.clone();
            async move {
                // The step error is logged, so it is fixed text.
                commit::run(&pool, &settings, input)
                    .await
                    .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                To::done()
            }
        })
        .name(COMMIT_QUEUE)
        .pool(pool)
        .build()
        .await?;
    supervisor.add_capped(COMMIT_QUEUE, &job, CONCURRENCY);
    Ok(())
}
