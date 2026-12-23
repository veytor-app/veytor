//! The scheduled jobs of Fast Apply (career-site-and-fast-apply §§5.11, 7.6): sending the queued
//! confirmation emails and reconciling the uploads no submission took.

use std::sync::Arc;

use ats_core::ai::Clock;
use ats_core::fast_apply::delivery::ConfirmationMail;
use ats_core::fast_apply::upload;
use ats_core::storage::ObjectStore;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use underway::job::JobHandle;
use underway::{Job, To};

use crate::WorkerError;

/// Queue name of the job that sends the queued confirmation emails.
pub const CONFIRMATION_EMAIL_JOB: &str = "fast_apply.confirmation_email";
/// Queue name of the job that sweeps the upload orphans.
pub const UPLOAD_SWEEP_JOB: &str = "fast_apply.upload_sweep";

const CONFIRMATION_EMAIL_SCHEDULE: &str = "*/10 * * * * *[UTC]";
const UPLOAD_SWEEP_SCHEDULE: &str = "0 */5 * * * *[UTC]";

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Tick {}

pub(crate) async fn start_confirmation_email(
    pool: PgPool,
    mail: ConfirmationMail,
) -> Result<JobHandle, WorkerError> {
    let mail = mail.with_pool(pool.clone());
    let job = Job::builder()
        .step(move |_, Tick {}| {
            let mail = mail.clone();
            async move {
                mail.drain().await.map_err(|_| {
                    underway::task::Error::Retryable("sending confirmation emails failed".into())
                })?;
                To::done()
            }
        })
        .name(CONFIRMATION_EMAIL_JOB)
        .pool(pool)
        .build()
        .await?;
    let schedule = CONFIRMATION_EMAIL_SCHEDULE
        .parse()
        .map_err(|_| WorkerError::Schedule)?;
    job.schedule(&schedule, &Tick {}).await?;
    Ok(job.start())
}

pub(crate) async fn start_upload_sweep(
    pool: PgPool,
    store: Arc<dyn ObjectStore>,
    clock: Arc<dyn Clock>,
) -> Result<JobHandle, WorkerError> {
    let worker_pool = pool.clone();
    let job = Job::builder()
        .step(move |_, Tick {}| {
            let pool = worker_pool.clone();
            let store = store.clone();
            let clock = clock.clone();
            async move {
                upload::sweep_orphans(&pool, store.as_ref(), clock.now())
                    .await
                    .map_err(|_| {
                        underway::task::Error::Retryable("sweeping uploads failed".into())
                    })?;
                To::done()
            }
        })
        .name(UPLOAD_SWEEP_JOB)
        .pool(pool)
        .build()
        .await?;
    let schedule = UPLOAD_SWEEP_SCHEDULE
        .parse()
        .map_err(|_| WorkerError::Schedule)?;
    job.schedule(&schedule, &Tick {}).await?;
    Ok(job.start())
}
