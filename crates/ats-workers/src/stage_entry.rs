//! Transactional stage-entry queue adapter and lost-job recovery.

use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use ats_core::ai::Clock;
use ats_core::db::DbError;
use ats_core::email::EmailSender;
use ats_core::pipeline::automations::{
    self, Delivery, STAGE_ENTRY_JOB, StageEntryInput, StageEntryQueue,
};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use underway::{Job, To};

#[derive(Clone)]
pub struct StageEntrySettings {
    pub sender: Option<Arc<dyn EmailSender>>,
    pub clock: Arc<dyn Clock>,
    pub public_origin: Option<String>,
    pub lock_timeout: Duration,
    pub send_deadline: Duration,
}

#[derive(Clone)]
pub struct StageEntryJob(Job<StageEntryInput, ()>);

impl StageEntryQueue for StageEntryJob {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.0
                .enqueue_using(connection, input)
                .await
                .map_err(|error| DbError::Query(Box::new(error)))?;
            Ok(())
        })
    }
}

impl StageEntryJob {
    pub async fn build(
        pool: PgPool,
        settings: StageEntrySettings,
    ) -> Result<Self, underway::job::Error> {
        let worker_pool = pool.clone();
        Ok(Self(
            Job::builder()
                .step(move |_, input: StageEntryInput| {
                    let pool = worker_pool.clone();
                    let settings = settings.clone();
                    async move {
                        let delivery = Delivery {
                            sender: settings.sender.as_deref(),
                            clock: settings.clock.as_ref(),
                            public_origin: settings.public_origin.as_deref(),
                            lock_timeout: settings.lock_timeout,
                            send_deadline: settings.send_deadline,
                            monotonic: &std::time::Instant::now,
                        };
                        automations::run_transition(&pool, &delivery, input)
                            .await
                            .map_err(|_| {
                                underway::task::Error::Retryable(
                                    "stage entry delivery needs a retry".into(),
                                )
                            })?;
                        To::done()
                    }
                })
                .retry_policy(
                    underway::task::RetryPolicy::builder()
                        .max_attempts(5)
                        .build(),
                )
                .name(STAGE_ENTRY_JOB)
                .pool(pool)
                .build()
                .await?,
        ))
    }

    pub(crate) fn start(&self) -> underway::job::JobHandle {
        self.0.start()
    }
}

const RECOVER_JOB: &str = "pipeline.stage_entry_recovery";
const RECOVER_SCHEDULE: &str = "0 */5 * * * *[UTC]";

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Recover {}

pub(crate) async fn start_recovery(
    pool: PgPool,
    queue: StageEntryJob,
    settings: StageEntrySettings,
) -> Result<underway::job::JobHandle, crate::WorkerError> {
    let worker_pool = pool.clone();
    let job = Job::builder()
        .step(move |_, Recover {}| {
            let pool = worker_pool.clone();
            let queue = queue.clone();
            let settings = settings.clone();
            async move {
                automations::recover(
                    &pool,
                    settings.clock.as_ref(),
                    &queue,
                    settings.lock_timeout,
                )
                .await
                .map_err(|_| {
                    underway::task::Error::Retryable("stage entry recovery needs a retry".into())
                })?;
                To::done()
            }
        })
        .name(RECOVER_JOB)
        .pool(pool)
        .build()
        .await?;
    let schedule = RECOVER_SCHEDULE
        .parse()
        .map_err(|_| crate::WorkerError::Schedule)?;
    job.schedule(&schedule, &Recover {}).await?;
    Ok(job.start())
}
