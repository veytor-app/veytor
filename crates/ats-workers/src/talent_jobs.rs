//! The talent index jobs on the queue (talent pool search spec §§6.1, 7.7; ADR 0012 sections 1
//! and 5). The job logic is [`ats_core::talent::jobs`]; the producers are
//! [`ats_core::talent::queue`], called by the writers themselves. Every input holds IDs only.

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::Clock;
use ats_core::geo::PostalGeocoder;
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
}

impl std::fmt::Debug for TalentSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TalentSettings")
            .field("embeds", &self.ai.is_some())
            .field("repair_batch", &self.repair_batch)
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
        }
    }
}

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
        });
        let refresh = talent_job!(pool, jobs, REFRESH_QUEUE, RefreshInput, refresh);
        let purge = talent_job!(pool, jobs, PURGE_QUEUE, PurgeTalentInput, purge);
        let backfill = talent_job!(pool, jobs, BACKFILL_QUEUE, BackfillInput, backfill);
        let maintain = talent_job!(pool, jobs, MAINTAIN_QUEUE, MaintainInput, maintain);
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
        })
    }

    /// Claims the backfills this release owes. A failure is logged, not fatal: the daily sweep
    /// claims them again, and reads never wait for them.
    pub(crate) async fn start_backfills(&self) {
        if self.jobs.start_backfills().await.is_err() {
            tracing::warn!("starting the talent index backfills failed");
        }
    }

    pub(crate) fn start(&self) -> ([CappedWorker; 4], JobHandle) {
        (
            [
                CappedWorker::start(self.refresh.worker(), REFRESH_CONCURRENCY),
                CappedWorker::start(self.purge.worker(), HOUSEKEEPING_CONCURRENCY),
                CappedWorker::start(self.backfill.worker(), HOUSEKEEPING_CONCURRENCY),
                CappedWorker::start(self.maintain.worker(), HOUSEKEEPING_CONCURRENCY),
            ],
            self.sweep.start(),
        )
    }
}
