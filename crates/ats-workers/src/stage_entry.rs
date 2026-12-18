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
pub struct StageEntryJob {
    job: Job<StageEntryInput, ()>,
    execution_budget: Duration,
}

impl StageEntryQueue for StageEntryJob {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.job
                .enqueue_using(&mut *connection, input)
                .await
                .map_err(automations::queue_error)?;
            // Underway 0.2's Job builder has no task timeout option. In the legacy
            // layout, set the timeout on the exact row just inserted by this transaction.
            let updated = sqlx::query(
                "UPDATE underway.task SET timeout = $3::float8 * interval '1 second'
                 WHERE task_queue_name = $4 AND state = 'pending'
                   AND input -> 'step_input' ->> 'organization_id' = $1::uuid::text
                   AND input -> 'step_input' ->> 'transition_id' = $2::uuid::text
                   AND xmin = pg_current_xact_id()::xid",
            )
            .bind(input.organization_id)
            .bind(input.transition_id)
            .bind(self.execution_budget.as_secs_f64())
            .bind(STAGE_ENTRY_JOB)
            .execute(connection)
            .await?;
            if updated.rows_affected() != 1 {
                return Err(DbError::Query(
                    "stage entry queue task missing or duplicated".into(),
                ));
            }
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
        let execution_budget =
            automations::transition_execution_budget(settings.send_deadline, settings.lock_timeout);
        Ok(Self {
            job: Job::builder()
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
                .retry_policy(automations::queue_retry_policy())
                .name(STAGE_ENTRY_JOB)
                .pool(pool)
                .build()
                .await?,
            execution_budget,
        })
    }

    pub(crate) fn start(&self) -> underway::job::JobHandle {
        self.job.start()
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
