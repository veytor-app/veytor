//! The talent index jobs on the queue (talent pool search spec §§6.1, 7.7; ADR 0012 sections 1
//! and 5). The job logic is [`ats_core::talent::jobs`]; the producers are
//! [`ats_core::talent::queue`], called by the writers themselves. Every input holds IDs only.

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::Clock;
use ats_core::geo::PostalGeocoder;
use ats_core::secret::Secret;
use ats_core::talent::hnsw::{DEFAULT_MAX_PER_ORG, IndexExecutor, IndexPolicy};
use ats_core::talent::jobs::{DEFAULT_REPAIR_BATCH, TalentAi, TalentJobs};
use ats_core::talent::queue::{
    BACKFILL_QUEUE, BackfillInput, MAINTAIN_QUEUE, MaintainInput, PURGE_QUEUE, PurgeTalentInput,
    REFRESH_QUEUE, RefreshInput,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use underway::job::JobHandle;
use underway::task::RetryPolicy;
use underway::{Job, To, ZonedSchedule};

use crate::WorkerError;
use crate::resume_jobs::CappedWorker;

/// Queue name of the daily sweep that enqueues one repair per organization.
pub const SWEEP_JOB: &str = "talent.maintenance_sweep";
/// When the sweep runs: daily, after the privacy retention sweep.
pub const SWEEP_SCHEDULE: &str = "0 30 3 * * *[UTC]";

/// The in-process index executor of a single-role install, `TALENT_INDEX_EXECUTOR=inprocess`.
pub const INDEX_JOB: &str = "talent_hnsw_index_job";
/// `TALENT_INDEX_EXECUTOR_POLL_SECONDS` unless configured, and the most it can be: the job runs
/// on a cron schedule of seconds.
pub const DEFAULT_INDEX_POLL_SECONDS: u32 = 30;
pub const MAX_INDEX_POLL_SECONDS: u32 = 59;

/// The refreshes one server runs at a time. Underway holds a connection of the workers' pool for
/// the whole task, the provider call included, and the job needs a second one for its
/// transactions, so this stays well below the connections the pool has to spare.
pub const REFRESH_CONCURRENCY: usize = 2;
/// The purges, backfill batches and repairs one server runs at a time, each.
pub const HOUSEKEEPING_CONCURRENCY: usize = 1;

/// What the talent jobs need besides what every worker has.
#[derive(Clone)]
pub struct TalentSettings {
    /// `None` without an LLM gateway: profiles are stored without embeddings.
    pub ai: Option<TalentAi>,
    pub geocoder: Arc<dyn PostalGeocoder>,
    pub lock_timeout: Duration,
    /// `TALENT_REPAIR_BATCH`.
    pub repair_batch: u32,
    /// `TALENT_DEDICATED_INDEX_MAX_PER_ORG`.
    pub max_indexes_per_org: u32,
    /// `Some` with `TALENT_INDEX_EXECUTOR=inprocess`: how often, in seconds, this process builds
    /// and drops the registered indexes itself. The role of its `DATABASE_URL` must own
    /// `talent_profile_embeddings`.
    pub inprocess_index_poll_seconds: Option<u32>,
}

impl std::fmt::Debug for TalentSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TalentSettings")
            .field("embeds", &self.ai.is_some())
            .field("repair_batch", &self.repair_batch)
            .field("max_indexes_per_org", &self.max_indexes_per_org)
            .field(
                "inprocess_index_poll_seconds",
                &self.inprocess_index_poll_seconds,
            )
            .finish_non_exhaustive()
    }
}

impl Default for TalentSettings {
    fn default() -> Self {
        Self {
            ai: None,
            geocoder: Arc::new(ats_core::geo::TsvPostalGeocoder::default()),
            lock_timeout: ats_core::config::DatabaseSettings::DEFAULT_LOCK_TIMEOUT,
            repair_batch: DEFAULT_REPAIR_BATCH,
            max_indexes_per_org: DEFAULT_MAX_PER_ORG,
            inprocess_index_poll_seconds: None,
        }
    }
}

/// Input of [`INDEX_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexPass {}

/// Input of [`SWEEP_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sweep {}

/// The step error is logged, so it is fixed text.
fn retry(error: ats_core::talent::jobs::Retry) -> underway::task::Error {
    underway::task::Error::Retryable(error.to_string())
}

fn retry_policy() -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(5)
        .initial_interval_ms(30_000)
        .max_interval_ms(900_000)
        .backoff_coefficient(2.0)
        .build()
}

macro_rules! talent_job {
    ($pool:expr, $jobs:expr, $name:expr, $input:ty, $run:ident) => {{
        let jobs = $jobs.clone();
        Job::builder()
            .step(move |_, input: $input| {
                let jobs = jobs.clone();
                async move {
                    jobs.$run(input).await.map_err(retry)?;
                    To::done()
                }
            })
            .retry_policy(retry_policy())
            .name($name)
            .pool($pool.clone())
            .build()
            .await?
    }};
}

/// The talent jobs, built and ready to start.
pub(crate) struct TalentWorkers {
    jobs: Arc<TalentJobs>,
    refresh: Job<RefreshInput, ()>,
    purge: Job<PurgeTalentInput, ()>,
    backfill: Job<BackfillInput, ()>,
    maintain: Job<MaintainInput, ()>,
    sweep: Job<Sweep, ()>,
    index: Option<Job<IndexPass, ()>>,
}

impl TalentWorkers {
    pub(crate) async fn build(
        pool: PgPool,
        keys: ats_core::candidates::identity::DigestKeys,
        clock: Arc<dyn Clock>,
        settings: TalentSettings,
    ) -> Result<Self, WorkerError> {
        let jobs = Arc::new(TalentJobs {
            pool: pool.clone(),
            keys,
            ai: settings.ai,
            geocoder: settings.geocoder,
            clock,
            lock_timeout: settings.lock_timeout,
            repair_batch: settings.repair_batch,
            index_policy: IndexPolicy {
                max_per_org: settings.max_indexes_per_org,
                ..IndexPolicy::default()
            },
        });
        let refresh = talent_job!(pool, jobs, REFRESH_QUEUE, RefreshInput, refresh);
        let purge = talent_job!(pool, jobs, PURGE_QUEUE, PurgeTalentInput, purge);
        let backfill = talent_job!(pool, jobs, BACKFILL_QUEUE, BackfillInput, backfill);
        let maintain = talent_job!(pool, jobs, MAINTAIN_QUEUE, MaintainInput, maintain);
        let index = match settings.inprocess_index_poll_seconds {
            Some(seconds) => index_job(pool.clone(), jobs.clock.clone(), seconds).await?,
            None => {
                tracing::info!(
                    "TALENT_INDEX_EXECUTOR is off: this process builds no talent pool index"
                );
                None
            }
        };
        let sweeping = jobs.clone();
        let sweep = Job::builder()
            .step(move |_, Sweep {}| {
                let jobs = sweeping.clone();
                async move {
                    jobs.sweep().await.map_err(retry)?;
                    To::done()
                }
            })
            .name(SWEEP_JOB)
            .pool(pool)
            .build()
            .await?;
        let schedule: ZonedSchedule = SWEEP_SCHEDULE.parse().map_err(|_| WorkerError::Schedule)?;
        sweep.schedule(&schedule, &Sweep {}).await?;
        Ok(Self {
            jobs,
            refresh,
            purge,
            backfill,
            maintain,
            sweep,
            index,
        })
    }

    /// Claims the backfills this release owes. A failure is logged, not fatal: the daily sweep
    /// claims them again, and reads never wait for them.
    pub(crate) async fn start_backfills(&self) {
        if self.jobs.start_backfills().await.is_err() {
            tracing::warn!("starting the talent index backfills failed");
        }
    }

    pub(crate) fn start(&self) -> ([CappedWorker; 4], Vec<JobHandle>) {
        let workers = [
            CappedWorker::start(self.refresh.worker(), REFRESH_CONCURRENCY),
            CappedWorker::start(self.purge.worker(), HOUSEKEEPING_CONCURRENCY),
            CappedWorker::start(self.backfill.worker(), HOUSEKEEPING_CONCURRENCY),
            CappedWorker::start(self.maintain.worker(), HOUSEKEEPING_CONCURRENCY),
        ];
        let mut schedulers = vec![self.sweep.start()];
        if let Some(index) = &self.index {
            schedulers.push(index.start());
        }
        (workers, schedulers)
    }
}

/// Builds [`INDEX_JOB`], unless the role of the process cannot build anything: then search stays
/// on the exact form and the log says why.
async fn index_job(
    pool: PgPool,
    clock: Arc<dyn Clock>,
    seconds: u32,
) -> Result<Option<Job<IndexPass, ()>>, WorkerError> {
    // The executor opens a connection of its own for each row, never one of this pool.
    let executor = IndexExecutor::new(Secret::new((*pool.connect_options()).clone()), clock);
    if let Err(error) = executor.check_ownership().await {
        tracing::error!(%error, "the in-process talent pool index executor did not start");
        return Ok(None);
    }
    let job = Job::builder()
        .step(move |_, IndexPass {}| {
            let executor = executor.clone();
            async move {
                executor
                    .run_once()
                    .await
                    .map_err(|error| underway::task::Error::Fatal(error.to_string()))?;
                To::done()
            }
        })
        .name(INDEX_JOB)
        .pool(pool)
        .build()
        .await?;
    let schedule: ZonedSchedule = format!("*/{seconds} * * * * *[UTC]")
        .parse()
        .map_err(|_| WorkerError::Schedule)?;
    job.schedule(&schedule, &IndexPass {}).await?;
    Ok(Some(job))
}
