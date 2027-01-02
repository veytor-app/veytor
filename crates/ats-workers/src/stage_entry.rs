//! Transactional stage-entry queue adapter and lost-job recovery.

use crate::supervisor::Supervisor;
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use crate::supervisor::restarted;
use ats_core::ai::Clock;
use ats_core::db::DbError;
use ats_core::email::EmailSender;
use ats_core::pipeline::automations::{
    self, Delivery, STAGE_ENTRY_JOB, StageEntryDispatch, StageEntryInput, StageEntryPolicy,
    StageEntryProducer, StageEntryPurpose, StageEntryQueue, StageEntryRecovery,
};
use ats_core::queue::{
    LegacyStageEntryRecovery, OrdinaryQueue, ProtectedQueueRuntime, ProtectedStageEntryQueue,
    QueueBackend, QueueHandler, RunOutcome, run_one,
};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use underway::{Job, To};

#[derive(Clone)]
pub struct StageEntrySettings {
    pub assessments: Option<Arc<dyn ats_core::queue::AssessmentQueue>>,
    pub keys: ats_core::candidates::identity::DigestKeys,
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
        self.enqueue_all(connection, std::slice::from_ref(input))
    }

    fn enqueue_all<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        inputs: &'a [StageEntryInput],
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            let jobs = automations::enqueue_job(&mut *connection, &self.job, inputs).await?;
            // Underway 0.2's Job builder has no task timeout option. In the legacy
            // layout, set the timeout on the exact rows just inserted by this transaction.
            // Their default priority and their `created_at`, the start of this transaction,
            // keep the read of the queue's index to the rows this transaction inserted.
            let updated = sqlx::query(
                "UPDATE underway.task SET timeout = $2::float8 * interval '1 second'
                 WHERE task_queue_name = $3 AND state = 'pending'
                   AND priority = 0 AND created_at = now()
                   AND input ->> 'job_id' = ANY($1::uuid[]::text[])",
            )
            .bind(jobs)
            .bind(self.execution_budget.as_secs_f64())
            .bind(STAGE_ENTRY_JOB)
            .execute(connection)
            .await?;
            if updated.rows_affected() != inputs.len() as u64 {
                return Err(DbError::Query(
                    "stage entry queue task missing or duplicated".into(),
                ));
            }
            Ok(())
        })
    }
}

impl StageEntryRecovery for StageEntryJob {
    fn recovery_eligible<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>> {
        LegacyStageEntryRecovery.recovery_eligible(connection, input)
    }
}

impl StageEntryDispatch for StageEntryJob {}

impl StageEntryJob {
    pub async fn build(
        pool: PgPool,
        settings: StageEntrySettings,
    ) -> Result<Self, underway::job::Error> {
        let worker_pool = pool.clone();
        let policy =
            StageEntryPolicy::new(settings.send_deadline, settings.lock_timeout).map_err(|_| {
                underway::job::Error::Database(sqlx::Error::Protocol(
                    "invalid stage-entry send deadline".into(),
                ))
            })?;
        let execution_budget = policy.execution_budget();
        Ok(Self {
            job: Job::builder()
                .step(move |_, input: StageEntryInput| {
                    let pool = worker_pool.clone();
                    let settings = settings.clone();
                    async move {
                        let delivery = Delivery {
                            assessments: settings.assessments.as_deref(),
                            keys: &settings.keys,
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
                .retry_policy(policy.retry_policy())
                .name(STAGE_ENTRY_JOB)
                .pool(pool)
                .build()
                .await?,
            execution_budget,
        })
    }

    pub(crate) fn supervise(&self, supervisor: &mut Supervisor) {
        supervisor.add(STAGE_ENTRY_JOB, &self.job);
    }
}

const RECOVER_JOB: &str = "pipeline.stage_entry_recovery";
const RECOVER_SCHEDULE: &str = "0 */5 * * * *[UTC]";

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Recover {}

pub(crate) async fn add_recovery(
    supervisor: &mut Supervisor,
    pool: PgPool,
    queue: StageEntryJob,
    settings: StageEntrySettings,
) -> Result<(), crate::WorkerError> {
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
    supervisor.add(RECOVER_JOB, &job);
    Ok(())
}

/// The protected-layout producer: records the single-use permit for the trusted domain
/// operation, then enqueues through the fixed queue operation. It never touches `underway`.
#[derive(Debug)]
pub struct ProtectedStageEntryDispatch {
    producer: StageEntryProducer,
}

impl ProtectedStageEntryDispatch {
    pub const fn new(producer: StageEntryProducer) -> Self {
        Self { producer }
    }
}

impl StageEntryQueue for ProtectedStageEntryDispatch {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        ProtectedStageEntryQueue.enqueue(connection, input)
    }

    fn enqueue_all<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        inputs: &'a [StageEntryInput],
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        ProtectedStageEntryQueue.enqueue_all(connection, inputs)
    }
}

impl StageEntryRecovery for ProtectedStageEntryDispatch {
    fn recovery_eligible<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>> {
        ProtectedStageEntryQueue.recovery_eligible(connection, input)
    }
}

impl StageEntryDispatch for ProtectedStageEntryDispatch {
    fn authorize<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
        purpose: StageEntryPurpose,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move { self.producer.authorize(connection, *input, purpose).await })
    }

    fn authorize_all<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        inputs: &'a [StageEntryInput],
        purpose: StageEntryPurpose,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.producer
                .authorize_all(connection, inputs, purpose)
                .await
        })
    }
}

/// Runs leased stage-entry tasks through the fixed queue operations.
pub struct ProtectedStageEntryHandler {
    pool: PgPool,
    settings: StageEntrySettings,
}

impl ProtectedStageEntryHandler {
    pub const fn new(pool: PgPool, settings: StageEntrySettings) -> Self {
        Self { pool, settings }
    }
}

impl QueueHandler for ProtectedStageEntryHandler {
    fn handle<'a>(
        &'a self,
        input: &'a serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = Result<bool, ()>> + Send + 'a>> {
        Box::pin(async move {
            let input: StageEntryInput = serde_json::from_value(input.clone()).map_err(|_| ())?;
            let settings = &self.settings;
            let delivery = Delivery {
                assessments: settings.assessments.as_deref(),
                keys: &settings.keys,
                sender: settings.sender.as_deref(),
                clock: settings.clock.as_ref(),
                public_origin: settings.public_origin.as_deref(),
                lock_timeout: settings.lock_timeout,
                send_deadline: settings.send_deadline,
                monotonic: &std::time::Instant::now,
            };
            automations::run_transition(&self.pool, &delivery, input)
                .await
                .map(|()| true)
                .map_err(|_| ())
        })
    }
}

/// Drains every due stage-entry task on `backend`; returns how many ran.
pub async fn drain_protected(
    backend: &dyn QueueBackend,
    handler: &dyn QueueHandler,
) -> Result<usize, DbError> {
    let mut ran = 0;
    while run_one(backend, OrdinaryQueue::StageEntry, handler).await? != RunOutcome::Idle {
        ran += 1;
    }
    Ok(ran)
}

/// Serves stage-entry work and the periodic recovery on the protected runtime until aborted.
pub fn spawn_protected(
    runtime: ProtectedQueueRuntime,
    pool: PgPool,
    dispatch: Arc<ProtectedStageEntryDispatch>,
    settings: StageEntrySettings,
) -> tokio::task::JoinHandle<()> {
    let handler = Arc::new(ProtectedStageEntryHandler::new(
        pool.clone(),
        settings.clone(),
    ));
    let runtime = Arc::new(runtime);
    let worker_pool = pool.clone();
    tokio::spawn(serve(
        move || {
            let runtime = runtime.clone();
            let handler = handler.clone();
            let pool = worker_pool.clone();
            async move {
                let Ok(organizations) = ats_core::assessments::jobs::organizations(&pool).await
                else {
                    tracing::error!("protected stage-entry organization lookup failed");
                    return;
                };
                for org in organizations {
                    let backend = runtime.for_organization(org.as_uuid());
                    if let Err(error) = drain_protected(&backend, handler.as_ref()).await {
                        tracing::error!(%error, "protected stage-entry worker failed");
                    }
                }
            }
        },
        move || {
            let pool = pool.clone();
            let settings = settings.clone();
            let dispatch = dispatch.clone();
            async move {
                if let Err(error) = automations::recover(
                    &pool,
                    settings.clock.as_ref(),
                    dispatch.as_ref(),
                    settings.lock_timeout,
                )
                .await
                {
                    tracing::error!(%error, "protected stage-entry recovery failed");
                }
            }
        },
    ))
}

const POLL_EVERY: Duration = Duration::from_secs(5);
const RECOVER_EVERY: Duration = Duration::from_secs(300);

async fn serve<D, R>(
    drain: impl Fn() -> D + Clone + Send + 'static,
    recover: impl Fn() -> R + Clone + Send + 'static,
) where
    D: Future<Output = ()> + Send + 'static,
    R: Future<Output = ()> + Send + 'static,
{
    // Two loops, so a long drain never holds back a recovery tick. Each one starts again after a
    // panic, and both end with the task.
    tokio::join!(
        restarted("stage-entry drain", move || every(
            POLL_EVERY,
            drain.clone()
        )),
        restarted("stage-entry recovery", move || every(
            RECOVER_EVERY,
            recover.clone()
        ))
    );
}

async fn every<F: Future<Output = ()>>(period: Duration, run: impl Fn() -> F) {
    let mut ticks = tokio::time::interval(period);
    loop {
        ticks.tick().await;
        run().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn recovery_keeps_its_schedule_while_a_drain_does_not_finish() {
        let (recovered, mut recoveries) = tokio::sync::mpsc::unbounded_channel();
        let server = tokio::spawn(serve(std::future::pending::<()>, move || {
            recovered.send(tokio::time::Instant::now()).unwrap();
            std::future::ready(())
        }));
        let mut at = Vec::new();
        for _ in 0..3 {
            at.push(
                tokio::time::timeout(RECOVER_EVERY * 2, recoveries.recv())
                    .await
                    .expect("recovery was held back by the drain")
                    .unwrap(),
            );
        }
        assert_eq!(at[2] - at[1], RECOVER_EVERY);
        server.abort();
    }
}
