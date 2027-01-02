//! Durable PostgreSQL background workers for Veytor, on the Underway job queue.
//!
//! Workers open their own connection pool, with the API pool's connection options, so the
//! connections the job queue holds while idle never starve the API's requests; they use the
//! `underway` schema that [`ats_core::db::migrate`] creates. They wait on PostgreSQL notifications for new tasks and stop
//! when [`Workers::shutdown`] is called (REL-03). Inside Underway, each worker also re-checks the
//! queue once a minute in case it missed a notification, and a scheduler loop per queue enqueues
//! cron-scheduled tasks; Veytor adds no polling loop of its own. A worker or scheduler that ends on
//! its own, for example on a lost database connection, starts again after a backoff.

pub mod extraction;
pub mod fast_apply_jobs;
mod import_commit_job;
pub mod import_jobs;
pub mod jobs;
pub mod offers;
pub mod outreach;
pub mod queue_upkeep;
pub mod resume_jobs;
pub mod scheduling;
pub mod screening;
pub mod spam_jobs;
pub mod stage_entry;
mod supervisor;
pub mod talent_jobs;
pub mod webhook_transport;
pub mod webhooks;

use std::sync::Arc;

use ats_core::ai::{Clock, PgUsageStore, SystemClock};
use ats_core::candidates::identity::{DigestKeys, KeyError};
use ats_core::fast_apply::delivery::ConfirmationMail;
use ats_core::imports::commit::CommitSettings;
use ats_core::imports::jobs::DryRun;
use ats_core::jobs::indexing::GOOGLE_INDEXING_QUEUE;
use ats_core::jobs::indexing::google::IndexingClient;
use ats_core::pipeline::automations::StageEntryDispatch;
use ats_core::portal::email_intents::{self, Confirmations};
use ats_core::privacy::erasure::Erasure;
use ats_core::privacy::jobs::{
    self as privacy_jobs, DEFAULT_RETENTION_SWEEP_SCHEDULE, DELETE_DUE_OBJECTS_JOB,
    DELETE_OBJECTS_JOB, DeleteDueObjectsJob, DeleteObjectsJob, ENQUEUE_DUE_DELETIONS_JOB,
    ENQUEUE_DUE_DELETIONS_SCHEDULE, EnqueueDueDeletions, EnqueueDueDeletionsJob,
    RETENTION_SWEEP_JOB, RetentionSweep, RetentionSweepJob, SWEEP_ORGANIZATION_JOB,
    SweepOrganizationJob,
};
use ats_core::privacy::notice::Dispatcher;
use ats_core::repo::object_deletions::DueClock;
use ats_core::resumes::location::AddressBackoff;
use ats_core::storage::ObjectStore;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tokio::sync::watch;
use underway::{Job, To, ZonedSchedule};

pub use supervisor::RestartPolicy;
use supervisor::Supervisor;

/// Queue name of the job that does nothing. It proves the queue works end to end.
pub const NOOP_JOB: &str = "system.noop";

/// Input of [`NOOP_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Noop {}

/// The [`NOOP_JOB`] job: one step that completes at once.
pub type NoopJob = Job<Noop, ()>;

/// Queue name of the job that deletes expired rows: LLM rate windows, sessions, and login
/// throttling windows (ADR 0003 §3). The name predates the session cleanup and is kept so the
/// recorded schedule stays valid.
pub const PURGE_RATE_WINDOWS_JOB: &str = "llm.purge_rate_windows";

/// When [`PURGE_RATE_WINDOWS_JOB`] runs: every ten minutes, in UTC. Expired rows are never read
/// again, so the interval only bounds how many rows wait to be deleted.
pub const PURGE_RATE_WINDOWS_SCHEDULE: &str = "0 */10 * * * *[UTC]";

/// Input of [`PURGE_RATE_WINDOWS_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeRateWindows {}

/// The [`PURGE_RATE_WINDOWS_JOB`] job: runs [`purge_expired`].
pub type PurgeRateWindowsJob = Job<PurgeRateWindows, ()>;

/// The step error of [`PURGE_RATE_WINDOWS_JOB`]: which purge failed. Underway logs a step error
/// with its `Display`, so the text is fixed (never SQL or driver text) and names every purge
/// that failed. The task is retried.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PurgeExpiredFailed {
    #[error("recovering abandoned Job Architect attempts failed")]
    Recovery,
    #[error("{0}; recovering abandoned Job Architect attempts failed")]
    PurgeAndRecovery(Box<PurgeExpiredFailed>),
    #[error("purging expired LLM rate windows failed")]
    RateWindows,
    #[error("purging expired sessions and login throttling windows failed")]
    AuthExpiry,
    #[error(
        "purging expired LLM rate windows failed; \
         purging expired sessions and login throttling windows failed"
    )]
    Both,
    #[error("purging expired applications and confirmation records failed")]
    Applications,
    #[error("{0}; purging expired applications and confirmation records failed")]
    PurgeAndApplications(Box<PurgeExpiredFailed>),
}

/// System scope: deletes the LLM rate windows before the current UTC minute
/// ([`PgUsageStore::purge_expired_rate_windows`]), then the expired sessions and ended login
/// throttling windows ([`ats_core::auth::cleanup::purge_expired`]). `clock` decides what has
/// expired. Both purges always run: a failure in the first does not skip the second, and the
/// error names each one that failed.
pub async fn purge_expired(pool: &PgPool, clock: &dyn Clock) -> Result<(), PurgeExpiredFailed> {
    let now = clock.now();
    let rate_windows = PgUsageStore::new(pool.clone())
        .purge_expired_rate_windows(now)
        .await
        .is_ok();
    let (auth, applications) = match ats_core::auth::cleanup::purge_expired(pool, now).await {
        Ok(_) => (true, true),
        Err(failed) => (!failed.others, !failed.applications),
    };
    let purges = match (rate_windows, auth) {
        (true, true) => Ok(()),
        (false, true) => Err(PurgeExpiredFailed::RateWindows),
        (true, false) => Err(PurgeExpiredFailed::AuthExpiry),
        (false, false) => Err(PurgeExpiredFailed::Both),
    };
    let purges = match (purges, applications) {
        (purges, true) => purges,
        (Ok(()), false) => Err(PurgeExpiredFailed::Applications),
        (Err(error), false) => Err(PurgeExpiredFailed::PurgeAndApplications(Box::new(error))),
    };
    match PgUsageStore::new(pool.clone())
        .recover_abandoned_architect()
        .await
    {
        Ok(()) => purges,
        Err(_) => Err(match purges {
            Ok(()) => PurgeExpiredFailed::Recovery,
            Err(error) => PurgeExpiredFailed::PurgeAndRecovery(Box::new(error)),
        }),
    }
}

/// Builds [`PURGE_RATE_WINDOWS_JOB`] on `pool`. `clock` decides which rows have expired.
pub async fn purge_rate_windows_job(
    pool: PgPool,
    clock: Arc<dyn Clock>,
) -> Result<PurgeRateWindowsJob, WorkerError> {
    let purge_pool = pool.clone();
    Ok(Job::builder()
        .step(move |_cx, PurgeRateWindows {}| {
            let (pool, clock) = (purge_pool.clone(), clock.clone());
            async move {
                purge_expired(&pool, clock.as_ref())
                    .await
                    .map_err(|err| underway::task::Error::Retryable(err.to_string()))?;
                To::done()
            }
        })
        .name(PURGE_RATE_WINDOWS_JOB)
        .pool(pool)
        .build()
        .await?)
}

/// Job queue failures. `Display` never includes driver text; the cause stays reachable through
/// `source()` for the server log.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("worker identity digest key check failed: {0}")]
    IdentityKey(#[from] KeyError),
    #[error("the job queue failed")]
    Queue(#[from] underway::job::Error),
    /// Protected startup was refused: readiness did not hold or a queue could not be registered.
    #[error("the protected queue runtime is not ready")]
    ProtectedStartup(#[source] ats_core::db::DbError),
    /// A producer of jobs could not be built.
    #[error("a job producer could not be built")]
    Producer(#[from] ats_core::db::DbError),
    /// A job schedule in this crate does not parse.
    #[error("a job schedule is invalid")]
    Schedule,
    /// The consent notice minimums of the Country Packs could not be installed.
    #[error("the consent notice minimums could not be installed")]
    NoticeMinimums(#[source] ats_core::db::DbError),
}

/// Protected startup: connects the fixed queue runtime for `installation` on the authenticated
/// serving `pool`, then registers every ordinary queue. It refuses, registering nothing, unless
/// the installation, its independent approval and the committed cutover all verify.
pub async fn start_protected(
    pool: PgPool,
    installation: uuid::Uuid,
) -> Result<ats_core::queue::ProtectedQueueRuntime, WorkerError> {
    let runtime = ats_core::queue::ProtectedQueueRuntime::connect(pool, installation)
        .await
        .map_err(WorkerError::ProtectedStartup)?;
    for queue in ats_core::queue::OrdinaryQueue::ALL {
        runtime
            .register(queue)
            .await
            .map_err(WorkerError::ProtectedStartup)?;
    }
    Ok(runtime)
}

/// Builds [`NOOP_JOB`] on `pool`. Registers the queue in the database if it is not there yet.
pub async fn noop_job(pool: PgPool) -> Result<NoopJob, WorkerError> {
    Ok(Job::builder()
        .step(|_cx, Noop {}| async move { To::done() })
        .name(NOOP_JOB)
        .pool(pool)
        .build()
        .await?)
}

/// Parses `RETENTION_SWEEP_SCHEDULE`: a five-field cron expression (minute, hour, day of month,
/// month, day of week) in UTC, such as the default `0 3 * * *`.
pub fn retention_sweep_schedule(cron: &str) -> Result<ZonedSchedule, WorkerError> {
    let fields = cron.split_whitespace().collect::<Vec<_>>();
    if fields.len() != 5 {
        return Err(WorkerError::Schedule);
    }
    format!("0 {}[UTC]", fields.join(" "))
        .parse()
        .map_err(|_| WorkerError::Schedule)
}

/// Queue name of the job that sweeps the live pipeline event outbox (ADR 0009 §2).
pub const PIPELINE_EVENTS_SWEEP_JOB: &str = "pipeline.events_sweep";

/// When [`PIPELINE_EVENTS_SWEEP_JOB`] runs: every minute, in UTC. The horizon samples it
/// writes decide how far the stored sweep frontier may advance.
pub const PIPELINE_EVENTS_SWEEP_SCHEDULE: &str = "0 * * * * *[UTC]";

/// Input of [`PIPELINE_EVENTS_SWEEP_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepPipelineEvents {}

/// The [`PIPELINE_EVENTS_SWEEP_JOB`] job: runs [`ats_core::pipeline::events::sweep`], then
/// [`ats_core::portal::email_intents::sweep`], which shares its every-minute schedule so that it
/// holds no connections of its own.
pub type SweepPipelineEventsJob = Job<SweepPipelineEvents, ()>;

/// Builds [`PIPELINE_EVENTS_SWEEP_JOB`] on `pool`. `notices` is what confirmations still owed
/// are sent with: without it they wait.
pub async fn sweep_pipeline_events_job(
    pool: PgPool,
    clock: Arc<dyn Clock>,
    notices: Option<Dispatcher>,
) -> Result<SweepPipelineEventsJob, WorkerError> {
    let sweep_pool = pool.clone();
    Ok(Job::builder()
        .step(move |_cx, SweepPipelineEvents {}| {
            let pool = sweep_pool.clone();
            let (clock, notices) = (clock.clone(), notices.clone());
            async move {
                ats_core::pipeline::events::sweep(&pool)
                    .await
                    .map_err(|_| {
                        underway::task::Error::Retryable(
                            "sweeping pipeline events failed".to_owned(),
                        )
                    })?;
                let confirmations = notices.as_ref().map(|notices| Confirmations {
                    keys: &notices.keys,
                    sender: notices.sender.as_ref(),
                    public_origin: &notices.public_origin,
                });
                email_intents::sweep(
                    &pool,
                    confirmations.as_ref(),
                    clock.as_ref(),
                    email_intents::SWEEP_SENDS_FOR,
                )
                .await
                .map_err(|_| {
                    underway::task::Error::Retryable(
                        "settling portal email intents failed".to_owned(),
                    )
                })?;
                To::done()
            }
        })
        .name(PIPELINE_EVENTS_SWEEP_JOB)
        .pool(pool)
        .build()
        .await?)
}

/// Queue name of the job that checks the address of resumes that nothing has checked yet (ADR
/// 0016 A11).
pub const RECORD_ADDRESSES_JOB: &str = "matching.record_addresses";

/// When [`RECORD_ADDRESSES_JOB`] runs: every minute, in UTC.
pub const RECORD_ADDRESSES_SCHEDULE: &str = "30 * * * * *[UTC]";

/// The most candidates one run of [`RECORD_ADDRESSES_JOB`] checks.
pub const RECORD_ADDRESSES_BATCH: u16 = 500;

/// Input of [`RECORD_ADDRESSES_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordAddresses {}

/// The [`RECORD_ADDRESSES_JOB`] job: runs
/// [`ats_core::resumes::location::record_unchecked_addresses`].
pub type RecordAddressesJob = Job<RecordAddresses, ()>;

/// Builds [`RECORD_ADDRESSES_JOB`] on `pool`.
pub async fn record_addresses_job(
    pool: PgPool,
    keys: DigestKeys,
    clock: Arc<dyn Clock>,
) -> Result<RecordAddressesJob, WorkerError> {
    let record_pool = pool.clone();
    // The candidates that keep failing, remembered from one run to the next.
    let backoff = Arc::new(tokio::sync::Mutex::new(AddressBackoff::default()));
    Ok(Job::builder()
        .step(move |_cx, RecordAddresses {}| {
            let (pool, keys) = (record_pool.clone(), keys.clone());
            let (backoff, clock) = (backoff.clone(), clock.clone());
            async move {
                ats_core::resumes::location::record_unchecked_addresses(
                    &pool,
                    &keys,
                    RECORD_ADDRESSES_BATCH,
                    &mut *backoff.lock().await,
                    clock.now(),
                )
                .await
                .map_err(|_| {
                    underway::task::Error::Retryable("checking resume addresses failed".to_owned())
                })?;
                To::done()
            }
        })
        .name(RECORD_ADDRESSES_JOB)
        .pool(pool)
        .build()
        .await?)
}

/// Queue name of the job that folds the board's stored stage counts (ADR 0008 §6).
pub const PIPELINE_COUNTS_FOLD_JOB: &str = "pipeline.counts_fold";

/// When [`PIPELINE_COUNTS_FOLD_JOB`] runs: every minute, in UTC.
pub const PIPELINE_COUNTS_FOLD_SCHEDULE: &str = "0 * * * * *[UTC]";

/// Input of [`PIPELINE_COUNTS_FOLD_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldPipelineCounts {}

/// The [`PIPELINE_COUNTS_FOLD_JOB`] job: runs [`ats_core::pipeline::counts::fold`].
pub type FoldPipelineCountsJob = Job<FoldPipelineCounts, ()>;

/// Builds [`PIPELINE_COUNTS_FOLD_JOB`] on `pool`.
pub async fn fold_pipeline_counts_job(pool: PgPool) -> Result<FoldPipelineCountsJob, WorkerError> {
    let fold_pool = pool.clone();
    Ok(Job::builder()
        .step(move |_cx, FoldPipelineCounts {}| {
            let pool = fold_pool.clone();
            async move {
                ats_core::pipeline::counts::fold(&pool).await.map_err(|_| {
                    underway::task::Error::Retryable(
                        "folding pipeline stage counts failed".to_owned(),
                    )
                })?;
                To::done()
            }
        })
        .name(PIPELINE_COUNTS_FOLD_JOB)
        .pool(pool)
        .build()
        .await?)
}

/// What the workers need besides the pool.
pub struct WorkerSettings {
    /// The identity digest keys, loaded and checked against the database by
    /// [`DigestKeys::load`] before the workers start (ADR 0010 section 2): the erasure and
    /// purge jobs compute phone digests, and a key that is not the one that made the stored
    /// digests would hide a number from them.
    pub digest_keys: DigestKeys,
    /// Decides what has expired, and when consent expiry, scheduled erasures, and retention are
    /// due.
    pub clock: Arc<dyn Clock>,
    /// Where erased candidates' and other queued stored objects are deleted. `None` when
    /// storage is not configured: then a due deletion fails and is retried until it is.
    pub storage: Option<Arc<dyn ObjectStore>>,
    /// Decides which scheduled object deletions are due: the database clock, except in tests.
    pub deletions_due: DueClock,
    /// When [`RETENTION_SWEEP_JOB`] runs.
    pub retention_sweep: ZonedSchedule,
    /// Email delivery and recovery for candidate privacy notices.
    pub notice_dispatcher: Option<Dispatcher>,
    /// The code channel and public origin for the phone privacy notice (ADR 0010 section 7).
    pub phone_notices: Option<ats_core::identity::notice::NoticeLane>,
    pub outreach_keys: Option<ats_core::outreach::keys::LinkKeys>,
    pub outreach_hash: Option<ats_core::messaging::hash_key::HashKey>,
    pub outreach_domain: Option<String>,
    pub stage_entry: Option<stage_entry::StageEntrySettings>,
    /// Reads the WhatsApp templates that the template check compares. `None`: its tasks are
    /// retried.
    pub template_reader: Option<Arc<dyn ats_core::messaging::templates::TemplateReader>>,
    /// Decrypts the messaging account of the template check.
    pub secrets: Option<Arc<ats_core::secrets::SecretKeys>>,
    /// `None` while screening messaging is not configured.
    pub screening: Option<screening::ScreeningSettings>,
    /// Sends the queued confirmation emails of applications. `None` without an email provider
    /// and a public origin: then they stay queued until their links expire.
    pub confirmation_mail: Option<ConfirmationMail>,
    /// Sends the queued emails of offers. `None` without an email provider and a public origin:
    /// then they stay queued.
    pub offer_mail: Option<ats_core::offers::delivery::Settings>,
    /// Sends scheduling invitations. `None` as `offer_mail`: their tasks stay queued.
    pub invitation_mail: Option<ats_core::scheduling::booking::delivery::Settings>,
    /// Writes, deletes, and purges the provider events of interviews. `None`: its tasks stay
    /// queued.
    pub calendar_sync: Option<ats_core::scheduling::booking::sync::Settings>,
    /// Sends the candidate's interview messages. `None` as `offer_mail`: their tasks stay queued.
    pub message_mail: Option<ats_core::scheduling::booking::messages::Settings>,
    /// Sends interview reminders. `None` as `offer_mail`: their tasks stay queued.
    pub reminder_mail: Option<ats_core::scheduling::booking::reminders::Settings>,
    pub webhooks: Option<webhooks::WebhookWorkerSettings>,
    /// What sends the Google Indexing notifications. `None` while the setting is off: then they
    /// are consumed and nothing is sent.
    pub google_indexing: Option<Arc<dyn IndexingClient>>,
    /// The resume parse and purge jobs. `None` without an LLM gateway: their tasks stay queued.
    pub resumes: Option<resume_jobs::ResumeSettings>,
    /// The talent index jobs.
    pub talent: talent_jobs::TalentSettings,
    /// When a worker or scheduler that ended starts again.
    pub restart: RestartPolicy,
}

impl std::fmt::Debug for WorkerSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerSettings")
            .field("storage", &self.storage.is_some())
            .field("retention_sweep", &self.retention_sweep)
            .field("deletions_due", &self.deletions_due)
            .finish_non_exhaustive()
    }
}

impl WorkerSettings {
    /// The system clock, no object storage, the default retention sweep schedule, and due
    /// deletions on the database clock.
    pub fn new(digest_keys: DigestKeys) -> Self {
        Self {
            digest_keys,
            clock: Arc::new(SystemClock),
            storage: None,
            deletions_due: DueClock::Database,
            notice_dispatcher: None,
            phone_notices: None,
            outreach_keys: None,
            outreach_hash: None,
            outreach_domain: None,
            stage_entry: None,
            screening: None,
            template_reader: None,
            secrets: None,
            confirmation_mail: None,
            offer_mail: None,
            invitation_mail: None,
            calendar_sync: None,
            message_mail: None,
            reminder_mail: None,
            webhooks: None,
            google_indexing: None,
            resumes: None,
            talent: talent_jobs::TalentSettings::default(),
            restart: RestartPolicy::default(),
            retention_sweep: retention_sweep_schedule(DEFAULT_RETENTION_SWEEP_SCHEDULE)
                .expect("the default retention sweep schedule parses"),
        }
    }
}

/// How long a row of an import waits for a lock before its run is retried.
const IMPORT_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// The jobs that start a worker when every setting of [`WorkerSettings`] is given.
pub const JOB_WORKERS: u32 = 60;

/// The jobs that also have a schedule, and so a running scheduler.
pub const SCHEDULERS: u32 = 23;

/// The connections the started jobs hold while idle: one notification listener per job's
/// worker, and an advisory lock and a listener per scheduler.
pub const IDLE_CONNECTIONS: u32 = JOB_WORKERS + 2 * SCHEDULERS;

/// The connections the fit jobs hold while all their tasks run, two for each task: the evaluation
/// and the re-score of one application run at the evaluation concurrency, the explanation at its
/// own, and the job re-evaluation, the job re-score, its recovery and the organization re-score at
/// the re-evaluation concurrency.
const FIT_CONNECTIONS: u32 = 2
    * (2 * resume_jobs::EVALUATION_CONCURRENCY
        + resume_jobs::EXPLANATION_CONCURRENCY
        + 4 * resume_jobs::REEVALUATION_CONCURRENCY) as u32;

/// The connections the talent refreshes hold while all their tasks run, two for each task: one
/// stays with the task while the provider answers, one serves its transactions.
const TALENT_CONNECTIONS: u32 = 2 * talent_jobs::REFRESH_CONCURRENCY as u32;

/// The notifications to Google one server sends at a time. A task holds its connection while
/// Google answers, two requests of up to 30 seconds each, so without a cap a slow Google would
/// take the connections of the other jobs. One also keeps two notifications of one job from
/// overtaking each other inside a process.
const INDEXING_CONCURRENCY: usize = 1;

/// The connections the Google Indexing task holds, two for each: the task's own and one that
/// reads what is public.
const INDEXING_CONNECTIONS: u32 = 2 * INDEXING_CONCURRENCY as u32;

/// The connections the detections hold while all their tasks run, two for each: the task's own
/// and its transaction.
const SPAM_CONNECTIONS: u32 = 2 * spam_jobs::DETECT_CONCURRENCY as u32;

/// The connections the template check holds while its task runs: the task's own and its
/// transaction. One task at a time, as each calls the provider.
const TEMPLATE_CHECK_CONNECTIONS: u32 = 2;

/// The size of the workers' own pool: the idle connections, as many again as the API's default
/// pool for the tasks that run, and those of the fit jobs and the talent refreshes, so they take
/// none from the others.
pub const POOL_CONNECTIONS: u32 = IDLE_CONNECTIONS
    + ats_core::config::DatabaseSettings::DEFAULT_MAX_CONNECTIONS
    + FIT_CONNECTIONS
    + TALENT_CONNECTIONS
    + webhooks::CONNECTIONS
    + INDEXING_CONNECTIONS
    + SPAM_CONNECTIONS
    + TEMPLATE_CHECK_CONNECTIONS
    + 2;

// A running resume task holds two connections of the workers' pool. Some of the spare ones stay
// for the other jobs. The fit jobs, the talent refreshes, the webhook
// attempts and the Google Indexing task have their own shares above.
const _: () = assert!(
    2 * (resume_jobs::PARSE_CONCURRENCY + resume_jobs::PURGE_CONCURRENCY)
        < ats_core::config::DatabaseSettings::DEFAULT_MAX_CONNECTIONS as usize
);

/// The running workers, one per job.
pub struct Workers {
    pool: PgPool,
    noop: NoopJob,
    purge_rate_windows: PurgeRateWindowsJob,
    delete_objects: DeleteObjectsJob,
    sweep_organization: SweepOrganizationJob,
    retention_sweep: RetentionSweepJob,
    delete_due_objects: DeleteDueObjectsJob,
    enqueue_due_deletions: EnqueueDueDeletionsJob,
    pipeline_events_sweep: SweepPipelineEventsJob,
    pipeline_counts_fold: FoldPipelineCountsJob,
    record_addresses: RecordAddressesJob,
    deliver_notice: Option<privacy_jobs::DeliverNoticeJob>,
    stage_entry: Option<stage_entry::StageEntryJob>,
    screening: Option<screening::ScreeningJobs>,
    webhook_queue: webhooks::DispatchQueue,
    supervisor: Supervisor,
    resumes: Option<resume_jobs::ResumeWorkers>,
}

impl std::fmt::Debug for Workers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workers")
            .field(
                "jobs",
                &[
                    NOOP_JOB,
                    PURGE_RATE_WINDOWS_JOB,
                    DELETE_OBJECTS_JOB,
                    SWEEP_ORGANIZATION_JOB,
                    RETENTION_SWEEP_JOB,
                    privacy_jobs::RECOVER_KEY_NOTICES_JOB,
                    DELETE_DUE_OBJECTS_JOB,
                    ENQUEUE_DUE_DELETIONS_JOB,
                    PIPELINE_EVENTS_SWEEP_JOB,
                    PIPELINE_COUNTS_FOLD_JOB,
                    RECORD_ADDRESSES_JOB,
                    fast_apply_jobs::UPLOAD_SWEEP_JOB,
                    fast_apply_jobs::CONFIRMATION_EMAIL_JOB,
                    ats_core::queue::PARSE_RESUME_QUEUE,
                    ats_core::queue::PURGE_AI_DERIVED_QUEUE,
                    ats_core::queue::RECOVER_RESUMES_QUEUE,
                ],
            )
            .field("running", &self.supervisor.jobs().len())
            .finish()
    }
}

impl Workers {
    /// Builds every job, records each job's schedule, and starts its worker (and, for a
    /// scheduled job, its scheduler) on `pool`. The database must be migrated. A worker or
    /// scheduler that ends on its own starts again ([`WorkerSettings::restart`]).
    pub async fn start(pool: PgPool, digest_keys: DigestKeys) -> Result<Self, WorkerError> {
        Self::start_with(pool, WorkerSettings::new(digest_keys)).await
    }

    /// [`Self::start`] with an injectable clock, for tests.
    pub async fn start_with_clock(
        pool: PgPool,
        digest_keys: DigestKeys,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, WorkerError> {
        Self::start_with(
            pool,
            WorkerSettings {
                clock,
                ..WorkerSettings::new(digest_keys)
            },
        )
        .await
    }

    /// [`Self::start`] with `settings`. The workers connect through a pool of their own of
    /// [`POOL_CONNECTIONS`], with `pool`'s connection options and acquire timeout; it opens
    /// connections on first use and closes on [`Self::shutdown`].
    pub async fn start_with(pool: PgPool, settings: WorkerSettings) -> Result<Self, WorkerError> {
        // Before a worker serves: its Country Pack's consent notice minimums (ADR 0012
        // section 5). The merge only raises a minimum, so the API and the worker may run it in
        // either order.
        ats_core::privacy::notice_minimums::install_country_pack_minimums(&pool)
            .await
            .map_err(WorkerError::NoticeMinimums)?;
        let pool = PgPoolOptions::new()
            .max_connections(POOL_CONNECTIONS)
            .acquire_timeout(pool.options().get_acquire_timeout())
            .connect_lazy_with((*pool.connect_options()).clone());
        settings.digest_keys.check_database(&pool).await?;
        if let Some(dispatcher) = &settings.notice_dispatcher {
            dispatcher.keys.check_database(&pool).await?;
        }
        let workers_pool = pool.clone();
        let mut supervisor = Supervisor::new(settings.restart);
        let stage_entry = match settings.stage_entry {
            Some(settings) => {
                let queue =
                    stage_entry::StageEntryJob::build(workers_pool.clone(), settings.clone())
                        .await?;
                stage_entry::add_recovery(
                    &mut supervisor,
                    workers_pool.clone(),
                    queue.clone(),
                    settings,
                )
                .await?;
                queue.supervise(&mut supervisor);
                Some(queue)
            }
            None => None,
        };
        // The notice lanes wake the stage emails that wait, through the same queue.
        let stages: Arc<dyn StageEntryDispatch> = match &stage_entry {
            Some(queue) => Arc::new(queue.clone()),
            None => Arc::new(ats_core::queue::NoStageEntry),
        };
        let phone_notices = settings.phone_notices.map(|mut lane| {
            lane.stages = Arc::clone(&stages);
            lane
        });
        let noop = noop_job(pool.clone()).await?;
        let purge_rate_windows =
            purge_rate_windows_job(pool.clone(), settings.clock.clone()).await?;
        let schedule: ZonedSchedule = PURGE_RATE_WINDOWS_SCHEDULE
            .parse()
            .map_err(|_| WorkerError::Schedule)?;
        purge_rate_windows
            .schedule(&schedule, &PurgeRateWindows {})
            .await?;
        let pipeline_events_sweep = sweep_pipeline_events_job(
            pool.clone(),
            settings.clock.clone(),
            settings.notice_dispatcher.clone(),
        )
        .await?;
        let every_minute: ZonedSchedule = PIPELINE_EVENTS_SWEEP_SCHEDULE
            .parse()
            .map_err(|_| WorkerError::Schedule)?;
        pipeline_events_sweep
            .schedule(&every_minute, &SweepPipelineEvents {})
            .await?;
        let pipeline_counts_fold = fold_pipeline_counts_job(pool.clone()).await?;
        let fold_schedule: ZonedSchedule = PIPELINE_COUNTS_FOLD_SCHEDULE
            .parse()
            .map_err(|_| WorkerError::Schedule)?;
        pipeline_counts_fold
            .schedule(&fold_schedule, &FoldPipelineCounts {})
            .await?;
        let record_addresses = record_addresses_job(
            pool.clone(),
            settings.digest_keys.clone(),
            settings.clock.clone(),
        )
        .await?;
        let record_schedule: ZonedSchedule = RECORD_ADDRESSES_SCHEDULE
            .parse()
            .map_err(|_| WorkerError::Schedule)?;
        record_addresses
            .schedule(&record_schedule, &RecordAddresses {})
            .await?;
        let queue_upkeep = queue_upkeep::queue_upkeep_job(pool.clone()).await?;
        let upkeep_schedule: ZonedSchedule = queue_upkeep::QUEUE_UPKEEP_SCHEDULE
            .parse()
            .map_err(|_| WorkerError::Schedule)?;
        queue_upkeep
            .schedule(&upkeep_schedule, &queue_upkeep::UpkeepQueue {})
            .await?;
        let delete_objects =
            privacy_jobs::delete_objects_job(pool.clone(), settings.storage.clone()).await?;
        let upload_sweep = settings
            .storage
            .clone()
            .map(|store| (store, settings.clock.clone()));
        let resume_store = (settings.storage.clone(), settings.clock.clone());
        let code_channel = phone_notices.as_ref().map(|lane| Arc::clone(&lane.channel));
        let sweep_clock = settings.clock.clone();
        let purge_interviews =
            ats_core::interviews::privacy::purge_consent_job(pool.clone(), settings.clock.clone())
                .await?;
        let delete_due_objects = privacy_jobs::delete_due_objects_job(
            pool.clone(),
            settings.storage,
            settings.deletions_due.clone(),
        )
        .await?;
        let enqueue_due_deletions = privacy_jobs::enqueue_due_deletions_job(
            pool.clone(),
            delete_due_objects.clone(),
            settings.deletions_due,
        )
        .await?;
        let every_five_minutes: ZonedSchedule = ENQUEUE_DUE_DELETIONS_SCHEDULE
            .parse()
            .map_err(|_| WorkerError::Schedule)?;
        enqueue_due_deletions
            .schedule(&every_five_minutes, &EnqueueDueDeletions {})
            .await?;
        let dispatcher = settings.notice_dispatcher.map(|mut dispatcher| {
            dispatcher.pool = pool.clone();
            dispatcher
        });
        let deliver_notice = match dispatcher.clone() {
            Some(dispatcher) => Some(privacy_jobs::deliver_notice_job(dispatcher).await?),
            None => None,
        };
        outreach::start(
            &mut supervisor,
            ats_core::repo::outreach::notice::Backstop {
                pool: pool.clone(),
                clock: settings.clock.clone(),
                email: dispatcher.clone(),
                links: settings.outreach_keys,
                hash: settings.outreach_hash,
                domain: settings.outreach_domain,
                phone: phone_notices.clone(),
                stages: Arc::clone(&stages),
            },
        )
        .await?;
        outreach::start_template_check(
            &mut supervisor,
            ats_core::outreach::template_check::TemplateCheck {
                pool: pool.clone(),
                clock: settings.clock.clone(),
                reader: settings.template_reader,
                secrets: settings.secrets,
                lock_timeout: IMPORT_LOCK_TIMEOUT,
            },
        )
        .await?;
        let commit_settings = CommitSettings {
            keys: settings.digest_keys.clone(),
            clock: settings.clock.clone(),
            lock_timeout: IMPORT_LOCK_TIMEOUT,
            public_origin: dispatcher
                .as_ref()
                .map(|dispatcher| dispatcher.public_origin.clone())
                .or_else(|| phone_notices.as_ref().map(|lane| lane.origin.clone())),
            email: dispatcher
                .as_ref()
                .map(|dispatcher| dispatcher.sender.clone()),
            deliver_notice: deliver_notice.clone(),
            phone: phone_notices.clone(),
            resumes: Arc::new(resume_jobs::ResumeQueues::build(pool.clone()).await?),
        };
        import_commit_job::add(&mut supervisor, pool.clone(), commit_settings).await?;
        let sweep_organization = privacy_jobs::sweep_organization_job(
            Erasure::new(pool.clone(), settings.digest_keys.clone()),
            settings.clock.clone(),
            dispatcher,
            phone_notices,
        )
        .await?;
        let recover_key_notices =
            privacy_jobs::recover_key_notices_job(pool.clone(), settings.clock.clone()).await?;
        let retention_sweep = privacy_jobs::retention_sweep_job(
            pool.clone(),
            sweep_organization.clone(),
            recover_key_notices.clone(),
            settings.clock.clone(),
        )
        .await?;
        retention_sweep
            .schedule(&settings.retention_sweep, &RetentionSweep {})
            .await?;
        let digest_keys = settings.digest_keys.clone();
        let screening = match settings.screening {
            Some(settings) => {
                let jobs =
                    screening::ScreeningJobs::build(workers_pool.clone(), settings, digest_keys)
                        .await?;
                jobs.supervise(&mut supervisor);
                Some(jobs)
            }
            None => None,
        };
        let resumes = match settings.resumes {
            Some(resumes) => {
                let keys = settings.digest_keys.clone();
                let (store, clock) = resume_store;
                let jobs_pool = workers_pool.clone();
                Some(
                    resume_jobs::ResumeWorkers::build(workers_pool.clone(), move |queue| {
                        let fit = ats_core::fit::job::FitJobs {
                            pool: jobs_pool.clone(),
                            keys: keys.clone(),
                            gateway: resumes.gateway.clone(),
                            queue: queue.clone(),
                            clock: clock.clone(),
                            lock_timeout: resumes.lock_timeout,
                        };
                        let jobs = ats_core::resumes::job::ResumeJobs {
                            pool: jobs_pool,
                            keys,
                            gateway: resumes.gateway,
                            store,
                            extractor: resumes.extractor,
                            images: resumes.images,
                            queue,
                            clock,
                            lock_timeout: resumes.lock_timeout,
                        };
                        (jobs, fit)
                    })
                    .await?,
                )
            }
            None => None,
        };
        let talent = talent_jobs::TalentWorkers::build(
            workers_pool.clone(),
            settings.digest_keys.clone(),
            settings.clock.clone(),
            settings.talent,
        )
        .await?;
        talent.start_backfills().await;
        talent.supervise(&mut supervisor);
        if let Some(resumes) = &resumes {
            resumes.supervise(&mut supervisor);
            resume_jobs::add_rescore_sweep(
                &mut supervisor,
                workers_pool.clone(),
                resumes.queues().clone(),
                sweep_clock,
            )
            .await?;
            resume_jobs::add_digest_sweep(
                &mut supervisor,
                workers_pool.clone(),
                resumes.queues().clone(),
            )
            .await?;
        }
        spam_jobs::add(
            &mut supervisor,
            pool.clone(),
            settings.clock.clone(),
            settings.digest_keys.clone(),
        )
        .await?;
        import_jobs::add_sweep(&mut supervisor, pool.clone(), settings.clock.clone()).await?;
        if let Some((store, clock)) = upload_sweep {
            import_jobs::add_inspect(&mut supervisor, pool.clone(), store.clone(), clock.clone())
                .await?;
            let dry_run = DryRun {
                objects: store.clone(),
                keys: settings.digest_keys.clone(),
                code_channel,
            };
            import_jobs::add_dry_run(&mut supervisor, pool.clone(), dry_run, clock.clone()).await?;
            fast_apply_jobs::add_upload_sweep(&mut supervisor, pool.clone(), store, clock).await?;
        }
        if let Some(mail) = settings.confirmation_mail {
            fast_apply_jobs::add_confirmation_email(&mut supervisor, pool.clone(), mail).await?;
        }
        if let Some(mail) = settings.offer_mail {
            offers::add_recovery(
                &mut supervisor,
                pool.clone(),
                settings.clock.clone(),
                mail.lock_timeout,
            )
            .await?;
            offers::add(&mut supervisor, pool.clone(), mail).await?;
        }
        scheduling::add_sweep(
            &mut supervisor,
            pool.clone(),
            settings.invitation_mail.is_some(),
            settings.reminder_mail.is_some(),
            settings
                .invitation_mail
                .as_ref()
                .map_or(scheduling::SWEEP_LOCK_TIMEOUT, |mail| mail.lock_timeout),
            settings.clock.clone(),
        )
        .await?;
        if let Some(sync) = settings.calendar_sync {
            scheduling::add_calendar_sync(&mut supervisor, pool.clone(), sync).await?;
        }
        if let Some(mail) = settings.message_mail {
            scheduling::add_messages(&mut supervisor, pool.clone(), mail).await?;
        }
        if let Some(mail) = settings.reminder_mail {
            scheduling::add_reminders(&mut supervisor, pool.clone(), mail).await?;
        }
        if let Some(mail) = settings.invitation_mail {
            scheduling::add_invitation(&mut supervisor, pool.clone(), mail).await?;
        }
        let webhook_queue = webhooks::DispatchQueue::build(pool.clone()).await?;
        if let Some(webhooks) = settings.webhooks {
            webhooks::add(
                &mut supervisor,
                pool.clone(),
                webhooks,
                settings.clock,
                webhook_queue.clone(),
            )
            .await?;
        }
        let google_indexing =
            jobs::google_indexing::google_indexing_job(pool.clone(), settings.google_indexing)
                .await?;
        supervisor.add_capped(
            GOOGLE_INDEXING_QUEUE,
            &google_indexing,
            INDEXING_CONCURRENCY,
        );
        supervisor.add(NOOP_JOB, &noop);
        supervisor.add(queue_upkeep::QUEUE_UPKEEP_JOB, &queue_upkeep);
        supervisor.add(PURGE_RATE_WINDOWS_JOB, &purge_rate_windows);
        supervisor.add(
            ats_core::interviews::privacy::PURGE_CONSENT_JOB,
            &purge_interviews,
        );
        supervisor.add(DELETE_OBJECTS_JOB, &delete_objects);
        supervisor.add(SWEEP_ORGANIZATION_JOB, &sweep_organization);
        supervisor.add(privacy_jobs::RECOVER_KEY_NOTICES_JOB, &recover_key_notices);
        supervisor.add(RETENTION_SWEEP_JOB, &retention_sweep);
        supervisor.add(DELETE_DUE_OBJECTS_JOB, &delete_due_objects);
        supervisor.add(ENQUEUE_DUE_DELETIONS_JOB, &enqueue_due_deletions);
        supervisor.add(PIPELINE_EVENTS_SWEEP_JOB, &pipeline_events_sweep);
        supervisor.add(PIPELINE_COUNTS_FOLD_JOB, &pipeline_counts_fold);
        supervisor.add(RECORD_ADDRESSES_JOB, &record_addresses);
        if let Some(job) = &deliver_notice {
            supervisor.add(privacy_jobs::DELIVER_NOTICE_JOB, job);
        }
        supervisor.start(&pool).await?;
        Ok(Self {
            pool: workers_pool,
            noop,
            purge_rate_windows,
            delete_objects,
            sweep_organization,
            retention_sweep,
            delete_due_objects,
            enqueue_due_deletions,
            pipeline_events_sweep,
            pipeline_counts_fold,
            record_addresses,
            deliver_notice,
            stage_entry,
            screening,
            webhook_queue,
            supervisor,
            resumes,
        })
    }

    /// The [`NOOP_JOB`] job, for enqueueing.
    pub fn noop(&self) -> &NoopJob {
        &self.noop
    }

    /// The [`PURGE_RATE_WINDOWS_JOB`] job, for enqueueing a run outside its schedule.
    pub fn purge_rate_windows(&self) -> &PurgeRateWindowsJob {
        &self.purge_rate_windows
    }

    /// The [`DELETE_OBJECTS_JOB`] job.
    pub fn delete_objects(&self) -> &DeleteObjectsJob {
        &self.delete_objects
    }

    /// The [`SWEEP_ORGANIZATION_JOB`] job.
    pub fn sweep_organization(&self) -> &SweepOrganizationJob {
        &self.sweep_organization
    }

    /// The [`RETENTION_SWEEP_JOB`] job, for enqueueing a run outside its schedule.
    pub fn retention_sweep(&self) -> &RetentionSweepJob {
        &self.retention_sweep
    }

    /// The [`PIPELINE_EVENTS_SWEEP_JOB`] job, for enqueueing a run outside its schedule.
    pub fn pipeline_events_sweep(&self) -> &SweepPipelineEventsJob {
        &self.pipeline_events_sweep
    }

    /// The [`PIPELINE_COUNTS_FOLD_JOB`] job, for enqueueing a run outside its schedule.
    pub fn pipeline_counts_fold(&self) -> &FoldPipelineCountsJob {
        &self.pipeline_counts_fold
    }

    /// The [`RECORD_ADDRESSES_JOB`] job, for enqueueing a run outside its schedule.
    pub fn record_addresses(&self) -> &RecordAddressesJob {
        &self.record_addresses
    }

    /// The [`DELETE_DUE_OBJECTS_JOB`] job.
    pub fn delete_due_objects(&self) -> &DeleteDueObjectsJob {
        &self.delete_due_objects
    }

    /// The [`ENQUEUE_DUE_DELETIONS_JOB`] job, for enqueueing a run outside its schedule.
    pub fn enqueue_due_deletions(&self) -> &EnqueueDueDeletionsJob {
        &self.enqueue_due_deletions
    }

    /// The queue for an attempt created by a candidate write.
    pub fn deliver_notice(&self) -> Option<&privacy_jobs::DeliverNoticeJob> {
        self.deliver_notice.as_ref()
    }

    pub fn stage_entry(&self) -> Option<&stage_entry::StageEntryJob> {
        self.stage_entry.as_ref()
    }

    pub fn screening(&self) -> Option<&screening::ScreeningJobs> {
        self.screening.as_ref()
    }

    pub fn resumes(&self) -> Option<&resume_jobs::ResumeWorkers> {
        self.resumes.as_ref()
    }

    /// The producer of delivery attempts.
    pub fn webhook_queue(&self) -> &webhooks::DispatchQueue {
        &self.webhook_queue
    }

    /// The queue name of every job with a running worker, and whether it has a scheduler too.
    pub fn jobs(&self) -> &[(&'static str, bool)] {
        self.supervisor.jobs()
    }

    /// Counts the worker and scheduler runs that ended without a requested shutdown.
    pub fn ended_runs(&self) -> watch::Receiver<u64> {
        self.supervisor.ended_runs()
    }

    /// Stops every worker. Each one finishes the tasks it is running (up to the task timeout),
    /// then returns. Returns the first worker error, after every worker was asked to stop.
    pub async fn shutdown(self) -> Result<(), WorkerError> {
        let stopped = self.supervisor.shutdown().await;
        self.pool.close().await;
        Ok(stopped?)
    }
}
