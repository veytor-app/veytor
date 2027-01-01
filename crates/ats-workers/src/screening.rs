//! The screening jobs (async screening spec §7.8, §7.9; ADR 0018 A3, A4, A7): delivery of one
//! outbound message, one debounced turn, and the sweep every fifteen minutes. Every input holds
//! IDs only.

use crate::supervisor::Supervisor;
use std::{future::Future, num::NonZeroUsize, pin::Pin, sync::Arc, time::Duration, time::Instant};

use ats_core::candidates::identity::DigestKeys;
use ats_core::db::DbError;
use ats_core::messaging::MessagingChannel;
use ats_core::messaging::delivery::{self, Outcome};
use ats_core::messaging::hash_key::HashKey;
use ats_core::messaging::inbound::Services;
use ats_core::messaging::tokens::PageTokenKey;
use ats_core::messaging::turns;
use ats_core::queue::{
    MessageDeliveryInput, MessageDeliveryQueue, ScreeningTurnInput, ScreeningTurnQueue,
};
use ats_core::resumes::hooks::Hooks;
use ats_core::secrets::SecretKeys;
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use underway::task::RetryPolicy;
use underway::{Job, To};

use crate::resume_jobs::ResumeQueues;

/// Queue name of the job that sends one outbound message.
pub const DELIVER_JOB: &str = "messaging.deliver";
/// Queue name of the job that handles one turn.
pub const TURN_JOB: &str = "screening.turn";
/// How often the worker of [`TURN_JOB`] looks for a turn whose debounce has ended: a delayed task
/// notifies nobody when it is due.
const TURN_POLL_PERIOD: Duration = Duration::from_secs(2);
/// Queue name of the sweep.
pub const EXPIRE_SWEEP_JOB: &str = "screening.expire_sweep";
/// When [`EXPIRE_SWEEP_JOB`] runs: every fifteen minutes, in UTC.
pub const EXPIRE_SWEEP_SCHEDULE: &str = "0 */15 * * * *[UTC]";

/// What the screening jobs need besides the pool.
#[derive(Clone)]
pub struct ScreeningSettings {
    pub upload: ats_core::messaging::audio::UploadSettings,
    pub storage: Option<Arc<dyn ats_core::storage::ObjectStore>>,
    pub gateway: Option<ats_core::ai::LlmGateway>,
    pub hash_key: HashKey,
    pub page_key: PageTokenKey,
    /// One channel per kind.
    pub channels: Vec<Arc<dyn MessagingChannel>>,
    pub secret_keys: Option<Arc<SecretKeys>>,
    /// The origin of the answer page's links.
    pub public_origin: String,
    /// `SCREENING_REPLY_DAYS`.
    pub reply_days: u32,
    /// `SCREENING_TURN_DEBOUNCE_SECONDS`.
    pub turn_debounce: Duration,
    pub lock_timeout: Duration,
}

/// The producer side of the screening queues, on the caller's transaction. Its jobs are never
/// started: they only give each task its queue and retry policy.
#[derive(Clone)]
pub struct ScreeningQueues {
    delivery: Job<MessageDeliveryInput, ()>,
    turns: Job<ScreeningTurnInput, ()>,
    debounce: Duration,
}

/// Five sends are the message's own limit, counted at the claim; the spare attempts cover a
/// delivery that found another one holding the message.
fn delivery_retry_policy() -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(8)
        .initial_interval_ms(30_000)
        .max_interval_ms(900_000)
        .backoff_coefficient(2.0)
        .build()
}

fn turn_retry_policy() -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(5)
        .initial_interval_ms(5_000)
        .max_interval_ms(300_000)
        .backoff_coefficient(2.0)
        .build()
}

impl ScreeningQueues {
    pub async fn build(pool: PgPool, debounce: Duration) -> Result<Self, underway::job::Error> {
        let delivery = Job::builder()
            .step(|_, _: MessageDeliveryInput| async move { To::done() })
            .retry_policy(delivery_retry_policy())
            .name(DELIVER_JOB)
            .pool(pool.clone())
            .build()
            .await?;
        let turns = Job::builder()
            .step(|_, _: ScreeningTurnInput| async move { To::done() })
            .retry_policy(turn_retry_policy())
            .name(TURN_JOB)
            .pool(pool)
            .build()
            .await?;
        Ok(Self {
            delivery,
            turns,
            debounce,
        })
    }
}

fn queue_error(error: underway::job::Error) -> DbError {
    DbError::Query(Box::new(error))
}

impl MessageDeliveryQueue for ScreeningQueues {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a MessageDeliveryInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.delivery
                .enqueue_using(connection, input)
                .await
                .map_err(queue_error)?;
            Ok(())
        })
    }

    fn is_live<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a MessageDeliveryInput,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>> {
        Box::pin(async move {
            Ok(sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM underway.task
                 WHERE task_queue_name = $3 AND state IN ('pending', 'in_progress')
                   AND input -> 'step_input' ->> 'organization_id' = $1::uuid::text
                   AND input -> 'step_input' ->> 'message_id' = $2::uuid::text)",
            )
            .bind(input.organization_id)
            .bind(input.message_id)
            .bind(DELIVER_JOB)
            .fetch_one(connection)
            .await?)
        })
    }
}

impl ScreeningTurnQueue for ScreeningQueues {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a ScreeningTurnInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            let delay = i64::try_from(self.debounce.as_millis())
                .ok()
                .and_then(|millis| jiff::Span::new().try_milliseconds(millis).ok())
                .ok_or_else(|| DbError::Query("the turn debounce is out of range".into()))?;
            self.turns
                .enqueue_after_using(connection, input, delay)
                .await
                .map_err(queue_error)?;
            Ok(())
        })
    }
}

/// The screening jobs of one worker process.
struct Context {
    pool: PgPool,
    settings: ScreeningSettings,
    queues: ScreeningQueues,
    keys: DigestKeys,
    resumes: ResumeQueues,
}

impl Context {
    fn services(&self) -> Services<'_> {
        Services {
            hash_key: &self.settings.hash_key,
            secret_keys: self.settings.secret_keys.as_deref(),
            delivery: &self.queues,
            turns: &self.queues,
            page_key: &self.settings.page_key,
            resumes: Hooks {
                keys: &self.keys,
                queue: &self.resumes,
            },
        }
    }

    async fn deliver(&self, input: MessageDeliveryInput) -> underway::task::Result<()> {
        let settings = delivery::Settings {
            session: self.services(),
            channels: &self.settings.channels,
            secret_keys: self.settings.secret_keys.as_deref(),
            public_origin: &self.settings.public_origin,
            reply_days: self.settings.reply_days,
            lock_timeout: self.settings.lock_timeout,
            monotonic: &Instant::now,
        };
        match delivery::deliver(&self.pool, &settings, input).await {
            Ok(Outcome::Retry | Outcome::Busy) | Err(_) => Err(retry("message delivery")),
            Ok(Outcome::Sent | Outcome::Skipped | Outcome::Failed | Outcome::Nothing) => Ok(()),
        }
    }

    async fn turn(&self, input: ScreeningTurnInput) -> underway::task::Result<()> {
        let audio = ats_core::messaging::audio::Settings {
            store: self.settings.storage.as_deref(),
            channels: &self.settings.channels,
            gateway: self.settings.gateway.as_ref(),
            upload: self.settings.upload,
        };
        turns::handle_audio(
            &self.pool,
            &self.services(),
            self.settings.lock_timeout,
            input,
            &audio,
        )
        .await
        .map(|_| ())
        .map_err(|_| retry("a screening turn"))
    }

    async fn sweep(&self) -> underway::task::Result<()> {
        turns::sweep_all(
            &self.pool,
            &self.services(),
            self.settings.lock_timeout,
            self.settings.upload,
        )
        .await
        .map(|_| ())
        .map_err(|_| retry("the screening sweep"))
    }
}

/// The step error is logged, so it is fixed text: never SQL, a body, or an address.
fn retry(what: &str) -> underway::task::Error {
    underway::task::Error::Retryable(format!("{what} needs a retry"))
}

/// Input of [`EXPIRE_SWEEP_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepScreening {}

/// The running screening jobs.
pub struct ScreeningJobs {
    queues: ScreeningQueues,
    delivery: Job<MessageDeliveryInput, ()>,
    turns: Job<ScreeningTurnInput, ()>,
    sweep: Job<SweepScreening, ()>,
}

impl ScreeningJobs {
    pub(crate) async fn build(
        pool: PgPool,
        settings: ScreeningSettings,
        keys: DigestKeys,
    ) -> Result<Self, crate::WorkerError> {
        let queues = ScreeningQueues::build(pool.clone(), settings.turn_debounce).await?;
        let context = Arc::new(Context {
            pool: pool.clone(),
            settings,
            queues: queues.clone(),
            keys,
            resumes: ResumeQueues::build(pool.clone()).await?,
        });
        let step = context.clone();
        let delivery = Job::builder()
            .step(move |_, input: MessageDeliveryInput| {
                let context = step.clone();
                async move {
                    context.deliver(input).await?;
                    To::done()
                }
            })
            .retry_policy(delivery_retry_policy())
            .name(DELIVER_JOB)
            .pool(pool.clone())
            .build()
            .await?;
        let step = context.clone();
        let turns = Job::builder()
            .step(move |_, input: ScreeningTurnInput| {
                let context = step.clone();
                async move {
                    context.turn(input).await?;
                    To::done()
                }
            })
            .retry_policy(turn_retry_policy())
            .name(TURN_JOB)
            .pool(pool.clone())
            .build()
            .await?;
        let sweep = Job::builder()
            .step(move |_, SweepScreening {}| {
                let context = context.clone();
                async move {
                    context.sweep().await?;
                    To::done()
                }
            })
            .name(EXPIRE_SWEEP_JOB)
            .pool(pool)
            .build()
            .await?;
        let schedule = EXPIRE_SWEEP_SCHEDULE
            .parse()
            .map_err(|_| crate::WorkerError::Schedule)?;
        sweep.schedule(&schedule, &SweepScreening {}).await?;
        Ok(Self {
            queues,
            delivery,
            turns,
            sweep,
        })
    }

    pub(crate) fn supervise(&self, supervisor: &mut Supervisor) {
        supervisor.add(DELIVER_JOB, &self.delivery);
        // As many turns at a time as Underway's own limit, the number of CPUs.
        let turns = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
        supervisor.add_polled(TURN_JOB, &self.turns, turns, TURN_POLL_PERIOD);
        supervisor.add(EXPIRE_SWEEP_JOB, &self.sweep);
    }

    /// The producers, for the request handlers.
    pub fn queues(&self) -> &ScreeningQueues {
        &self.queues
    }

    /// The [`EXPIRE_SWEEP_JOB`] job, for enqueueing a run outside its schedule.
    pub fn sweep(&self) -> &Job<SweepScreening, ()> {
        &self.sweep
    }
}
