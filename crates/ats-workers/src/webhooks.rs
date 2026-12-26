//! The webhook jobs: delivery attempts, the recovery of lost ones, and the daily cleanup.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ats_core::ai::Clock;
use ats_core::db::DbError;
use ats_core::gate_proposals;
use ats_core::secrets::SecretKeys;
use ats_core::webhooks::dispatch::{self, Dispatcher};
use ats_core::webhooks::places::{self, Places};
use ats_core::webhooks::settings::WebhookSettings;
use ats_core::webhooks::transport::WebhookTransport;
use ats_core::webhooks::{DISPATCH_QUEUE, DispatchInput, QueueFuture, WebhookQueue};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use underway::{Job, To};

use crate::{WorkerError, supervisor::Supervisor};

/// The connections the dispatch tasks hold while all of them run, two for each: the task's own
/// stays open for the whole attempt, and one serves the attempt's transactions.
pub(crate) const CONNECTIONS: u32 = 2 * places::ATTEMPTS as u32;

/// The queue priority of a task enqueued with a delay. It is behind a new delivery's, so tasks
/// that wait (put back, or due for a retry) never stand in front of one.
const DELAYED_PRIORITY: i32 = -1;

pub const RECOVERY_JOB: &str = "webhooks.recovery";
pub const RECOVERY_SCHEDULE: &str = "0 */5 * * * *[UTC]";
pub const RETENTION_JOB: &str = "webhooks.retention";
pub const RETENTION_SCHEDULE: &str = "0 30 3 * * *[UTC]";

/// What delivering needs besides the pool.
#[derive(Clone)]
pub struct WebhookWorkerSettings {
    pub keys: Option<Arc<SecretKeys>>,
    pub settings: Arc<WebhookSettings>,
    pub lock_timeout: Duration,
    pub transport: Arc<dyn WebhookTransport>,
}

/// The producer side of [`DISPATCH_QUEUE`] in the single-role layout.
#[derive(Clone)]
pub struct DispatchQueue {
    job: Job<DispatchInput, ()>,
    delayed: Job<DispatchInput, ()>,
}

impl DispatchQueue {
    /// Registers the queue. The job built here is never started: it only enqueues.
    pub async fn build(pool: PgPool) -> Result<Self, underway::job::Error> {
        let job = Job::builder()
            .step(|_, _: DispatchInput| async move { To::done() })
            .name(DISPATCH_QUEUE)
            .pool(pool)
            .build()
            .await?;
        Ok(Self {
            delayed: job.clone().with_priority(DELAYED_PRIORITY),
            job,
        })
    }
}

impl WebhookQueue for DispatchQueue {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a DispatchInput,
        delay: Duration,
    ) -> QueueFuture<'a> {
        Box::pin(async move {
            let job = if delay.is_zero() {
                &self.job
            } else {
                &self.delayed
            };
            let delay = i64::try_from(delay.as_millis())
                .ok()
                .and_then(|millis| jiff::Span::new().try_milliseconds(millis).ok())
                .ok_or_else(|| DbError::Query("a webhook retry delay is out of range".into()))?;
            job.enqueue_after_using(connection, input, delay)
                .await
                .map_err(|_| DbError::Query("enqueueing a webhook attempt failed".into()))?;
            Ok(())
        })
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Tick {}

/// Builds the three webhook jobs and hands them to the supervisor.
pub(crate) async fn add(
    supervisor: &mut Supervisor,
    pool: PgPool,
    settings: WebhookWorkerSettings,
    clock: Arc<dyn Clock>,
    queue: DispatchQueue,
) -> Result<(), WorkerError> {
    let dispatcher = Dispatcher {
        pool: pool.clone(),
        keys: settings.keys,
        settings: settings.settings,
        clock: clock.clone(),
        transport: settings.transport,
        queue: Arc::new(queue.clone()),
        lock_timeout: settings.lock_timeout,
        monotonic: Arc::new(Instant::now),
        jitter: Arc::new(Dispatcher::random_jitter),
        places: Places::default(),
    };
    let attempts = Job::builder()
        .step(move |_, input: DispatchInput| {
            let dispatcher = dispatcher.clone();
            async move {
                dispatcher.attempt(input).await.map_err(|_| {
                    underway::task::Error::Retryable("a webhook attempt needs a retry".into())
                })?;
                To::done()
            }
        })
        .name(DISPATCH_QUEUE)
        .pool(pool.clone())
        .build()
        .await?;

    let (recovery_pool, recovery_clock) = (pool.clone(), clock.clone());
    let lock_timeout = settings.lock_timeout;
    let recovery = Job::builder()
        .step(move |_, Tick {}| {
            let (pool, clock, queue) =
                (recovery_pool.clone(), recovery_clock.clone(), queue.clone());
            async move {
                dispatch::recover(&pool, clock.as_ref(), &queue, lock_timeout)
                    .await
                    .map_err(|_| {
                        underway::task::Error::Retryable("webhook recovery needs a retry".into())
                    })?;
                To::done()
            }
        })
        .name(RECOVERY_JOB)
        .pool(pool.clone())
        .build()
        .await?;
    recovery
        .schedule(
            &RECOVERY_SCHEDULE
                .parse()
                .map_err(|_| WorkerError::Schedule)?,
            &Tick {},
        )
        .await?;

    let retention_pool = pool.clone();
    let retention = Job::builder()
        .step(move |_, Tick {}| {
            let (pool, clock) = (retention_pool.clone(), clock.clone());
            async move {
                dispatch::purge(&pool, clock.as_ref()).await.map_err(|_| {
                    underway::task::Error::Retryable("webhook cleanup needs a retry".into())
                })?;
                // Gate decision proposals age out on the same schedule (MCP spec §5.5).
                gate_proposals::purge(&pool, clock.as_ref())
                    .await
                    .map_err(|_| {
                        underway::task::Error::Retryable("proposal cleanup needs a retry".into())
                    })?;
                To::done()
            }
        })
        .name(RETENTION_JOB)
        .pool(pool)
        .build()
        .await?;
    retention
        .schedule(
            &RETENTION_SCHEDULE
                .parse()
                .map_err(|_| WorkerError::Schedule)?,
            &Tick {},
        )
        .await?;

    // A task that was put back notifies nobody when it is due: the worker looks for it itself.
    supervisor.add_polled(
        DISPATCH_QUEUE,
        &attempts,
        places::ATTEMPTS,
        dispatch::PUT_BACK,
    );
    supervisor.add(RECOVERY_JOB, &recovery);
    supervisor.add(RETENTION_JOB, &retention);
    Ok(())
}
