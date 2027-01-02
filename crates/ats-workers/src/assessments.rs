//! Assessment delivery and deadline recovery use independent scheduled jobs.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, watch};

use ats_core::assessments::{
    credential::AssessmentLinkKey,
    delivery::{Delivery, Outcome, Route},
    jobs::{self, Producer},
    paging::{Cursor, Pace},
};
use ats_core::db::DbError;
use ats_core::ids::OrganizationId;
use ats_core::pipeline::automations::StageEntryDispatch;
use ats_core::queue::{
    AssessmentFinalization, AssessmentHandler, AssessmentInvitation, AssessmentWork, OrdinaryQueue,
    ProtectedAssessmentQueue, ProtectedQueueRuntime, run_assessment,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use underway::{Job, To, task::Error};

use crate::{
    WorkerError,
    supervisor::{Supervisor, restarted},
};

pub struct Mail {
    pub key: AssessmentLinkKey,
    pub origin: String,
    pub route: Route,
}

impl std::fmt::Debug for Mail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mail").finish_non_exhaustive()
    }
}

impl Mail {
    fn delivery<'a>(&'a self, pool: &'a PgPool) -> Delivery<'a> {
        Delivery {
            pool,
            key: Some(&self.key),
            origin: &self.origin,
            route: &self.route,
        }
    }
}

// Each worker holds its task connection while its database operations use a second one.
const CONCURRENCY: usize = 1;
pub(crate) const CONNECTIONS: u32 = 2 * 4 * CONCURRENCY as u32;

pub const SWEEP: &str = "assessments.sweep";
pub const MONITOR: &str = "assessments.overdue";
const MONITOR_SCHEDULE: &str = "0 * * * * *[UTC]";
const SCHEDULE: &str = "0 */5 * * * *[UTC]";

#[derive(Serialize, Deserialize)]
struct Tick {}

fn retry(_: DbError) -> Error {
    Error::Retryable("assessment work needs a retry".into())
}

pub(crate) async fn add(
    supervisor: &mut Supervisor,
    pool: PgPool,
    mail: Option<Mail>,
    stage_entry: Option<Arc<dyn StageEntryDispatch>>,
    timeout: Duration,
) -> Result<watch::Receiver<Option<Observation>>, WorkerError> {
    let producer = Arc::new(Producer::build(pool.clone()).await?);
    let mail = mail.map(Arc::new);
    let worker_pool = pool.clone();
    let queue = producer.clone();
    let finalize_stage_entry = stage_entry.clone();
    let finalize = Job::builder()
        .step(move |_, input: AssessmentFinalization| {
            let pool = worker_pool.clone();
            let producer = queue.clone();
            let stage_entry = finalize_stage_entry.clone();
            async move {
                producer
                    .run_finalization(&pool, input, timeout, stage_entry.as_deref())
                    .await
                    .map_err(retry)?;
                To::done()
            }
        })
        .name(jobs::FINALIZE)
        .pool(pool.clone())
        .build()
        .await?;
    supervisor.add_capped(jobs::FINALIZE, &finalize, CONCURRENCY);
    if let Some(settings) = mail.clone() {
        let worker_pool = pool.clone();
        let invitations = Job::builder()
            .step(move |_, input: AssessmentInvitation| {
                let pool = worker_pool.clone();
                let settings = settings.clone();
                async move {
                    match settings
                        .delivery(&pool)
                        .deliver(input)
                        .await
                        .map_err(retry)?
                    {
                        Outcome::Retry => {
                            Err(Error::Retryable("assessment invitation needs retry".into()))
                        }
                        _ => To::done(),
                    }
                }
            })
            .name(jobs::INVITATION)
            .pool(pool.clone())
            .build()
            .await?;
        supervisor.add_capped(jobs::INVITATION, &invitations, CONCURRENCY);
    }
    let worker_pool = pool.clone();
    let cursors = Arc::new(Mutex::new(Cursors::default()));
    let sweep = Job::builder()
        .step(move |_, _: Tick| {
            let pool = worker_pool.clone();
            let producer = producer.clone();
            let stage_entry = stage_entry.clone();
            let mail = mail.clone();
            let cursors = cursors.clone();
            async move {
                let mut cursors = cursors.lock().await;
                sweep(
                    &pool,
                    &*producer,
                    mail.as_deref(),
                    timeout,
                    stage_entry.as_deref(),
                    &mut cursors,
                )
                .await
                .map_err(retry)?;
                To::done()
            }
        })
        .name(SWEEP)
        .pool(pool.clone())
        .build()
        .await?;
    let schedule = SCHEDULE.parse().map_err(|_| WorkerError::Schedule)?;
    sweep.schedule(&schedule, &Tick {}).await?;
    supervisor.add_capped(SWEEP, &sweep, CONCURRENCY);
    let worker_pool = pool.clone();
    let (health, observations) = watch::channel(None);
    let monitor = Job::builder()
        .step(move |_, _: Tick| {
            let pool = worker_pool.clone();
            let health = health.clone();
            async move {
                observe(&pool, &health).await.map_err(retry)?;
                To::done()
            }
        })
        .name(MONITOR)
        .pool(pool)
        .build()
        .await?;
    let schedule = MONITOR_SCHEDULE
        .parse()
        .map_err(|_| WorkerError::Schedule)?;
    monitor.schedule(&schedule, &Tick {}).await?;
    supervisor.add_capped(MONITOR, &monitor, CONCURRENCY);
    Ok(observations)
}

/// Where each organization's bounded passes continue. A restart starts over.
#[derive(Default)]
struct Cursors {
    deadlines: HashMap<OrganizationId, Cursor>,
    invitations: HashMap<OrganizationId, Cursor>,
}

async fn sweep(
    pool: &PgPool,
    producer: &dyn ats_core::queue::AssessmentQueue,
    mail: Option<&Mail>,
    timeout: Duration,
    stage_entry: Option<&dyn StageEntryDispatch>,
    cursors: &mut Cursors,
) -> Result<(), DbError> {
    let pace = Pace::default();
    let mut failed = false;
    for org in jobs::organizations(pool).await? {
        let cursor = cursors.deadlines.entry(org).or_default();
        failed |= jobs::sweep_from(pool, org, timeout, stage_entry, pace, cursor)
            .await
            .is_err();
        if let Some(mail) = mail {
            let cursor = cursors.invitations.entry(org).or_default();
            failed |= mail
                .delivery(pool)
                .recover_from(org, producer, pace, cursor)
                .await
                .is_err();
        }
    }
    if failed {
        return Err(DbError::Query("assessment sweep needs retry".into()));
    }
    Ok(())
}

async fn observe(
    pool: &PgPool,
    health: &watch::Sender<Option<Observation>>,
) -> Result<(), DbError> {
    let sent = Instant::now();
    match jobs::overdue(pool).await {
        Ok((observed_at, count, oldest_seconds)) => {
            health.send_replace(Some(Observation {
                sent,
                observed_at,
                count,
                oldest_seconds,
            }));
            Ok(())
        }
        Err(error) => {
            health.send_replace(None);
            Err(error)
        }
    }
}

/// The same domain work runs on the restricted login, with no Underway producer.
pub struct ProtectedHandler {
    pool: PgPool,
    producer: Arc<ProtectedAssessmentQueue>,
    mail: Option<Mail>,
    stage_entry: Option<Arc<dyn StageEntryDispatch>>,
    timeout: Duration,
    health: watch::Sender<Option<Observation>>,
    cursors: Mutex<Cursors>,
}

impl ProtectedHandler {
    pub fn new(
        pool: PgPool,
        producer: Arc<ProtectedAssessmentQueue>,
        mail: Option<Mail>,
        stage_entry: Option<Arc<dyn StageEntryDispatch>>,
        timeout: Duration,
    ) -> Self {
        Self {
            pool,
            producer,
            mail,
            stage_entry,
            timeout,
            health: watch::channel(None).0,
            cursors: Mutex::default(),
        }
    }
}

impl AssessmentHandler for ProtectedHandler {
    fn handle(
        &self,
        work: AssessmentWork,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<bool, ()>> + Send + '_>> {
        Box::pin(async move {
            match work {
                AssessmentWork::Invitation(job) => {
                    let Some(mail) = &self.mail else {
                        return Ok(false);
                    };
                    match mail
                        .delivery(&self.pool)
                        .deliver(job)
                        .await
                        .map_err(|_| ())?
                    {
                        Outcome::Parked => return Ok(false),
                        Outcome::Retry => return Err(()),
                        Outcome::Stale | Outcome::Sent | Outcome::Failed => {}
                    }
                }
                AssessmentWork::Finalize(job) => self
                    .producer
                    .run_finalization(&self.pool, job, self.timeout, self.stage_entry.as_deref())
                    .await
                    .map_err(|_| ())?,
                AssessmentWork::Sweep => sweep(
                    &self.pool,
                    self.producer.as_ref(),
                    self.mail.as_ref(),
                    self.timeout,
                    self.stage_entry.as_deref(),
                    &mut *self.cursors.lock().await,
                )
                .await
                .map_err(|_| ())?,
                AssessmentWork::Overdue => {
                    observe(&self.pool, &self.health).await.map_err(|_| ())?
                }
            }
            Ok(true)
        })
    }
}

/// One independent lane per queue. The database gates each scheduled window and every claim.
pub async fn run_protected(runtime: ProtectedQueueRuntime, handler: ProtectedHandler) {
    let health = handler.health.clone();
    let pool = handler.pool.clone();
    tokio::join!(
        restarted(MONITOR, move || watchdog(health.subscribe())),
        run_lanes(runtime, pool, Arc::new(handler))
    );
}

/// The four protected queue lanes, each polled every second in a task of its own.
pub async fn run_lanes(
    runtime: ProtectedQueueRuntime,
    pool: PgPool,
    handler: Arc<dyn AssessmentHandler>,
) {
    let lane = |queue: OrdinaryQueue| {
        let (runtime, pool, handler) = (runtime.clone(), pool.clone(), handler.clone());
        restarted(queue.name(), move || {
            lane(runtime.clone(), pool.clone(), handler.clone(), queue)
        })
    };
    tokio::join!(
        lane(OrdinaryQueue::AssessmentInvitation),
        lane(OrdinaryQueue::AssessmentFinalize),
        lane(OrdinaryQueue::AssessmentSweep),
        lane(OrdinaryQueue::AssessmentOverdue)
    );
}

async fn lane(
    runtime: ProtectedQueueRuntime,
    pool: PgPool,
    handler: Arc<dyn AssessmentHandler>,
    queue: OrdinaryQueue,
) {
    let handler = handler.as_ref();
    let mut ticks = tokio::time::interval(Duration::from_secs(1));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        match queue {
            OrdinaryQueue::AssessmentSweep | OrdinaryQueue::AssessmentOverdue => {
                if runtime.schedule_assessment(queue).await.is_err()
                    || run_assessment(&runtime, queue, None, handler)
                        .await
                        .is_err()
                {
                    tracing::error!(
                        queue = queue.name(),
                        "protected assessment fleet work failed"
                    );
                }
            }
            _ => {
                let Ok(organizations) = jobs::organizations(&pool).await else {
                    tracing::error!("protected assessment organization lookup failed");
                    continue;
                };
                for org in organizations {
                    if run_assessment(&runtime, queue, Some(org.as_uuid()), handler)
                        .await
                        .is_err()
                    {
                        tracing::error!(queue = queue.name(), "protected assessment work failed");
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Observation {
    sent: Instant,
    observed_at: jiff::Timestamp,
    count: i64,
    oldest_seconds: i64,
}

impl Observation {
    // A delayed read cannot extend health, even if its database sample is newer.
    fn refresh(
        self,
        now: Instant,
        last: &mut Option<jiff::Timestamp>,
        expires: &mut Instant,
    ) -> bool {
        let until = self.sent + Duration::from_secs(120);
        if until <= now || last.is_some_and(|at| self.observed_at <= at) {
            return false;
        }
        *last = Some(self.observed_at);
        *expires = until;
        true
    }
}

/// The watchdog runs independently of the database and the job supervisor.
pub(crate) async fn watchdog(mut observations: watch::Receiver<Option<Observation>>) {
    let mut last = None;
    let mut expires = Instant::now() + Duration::from_secs(120);
    loop {
        tokio::select! {
            result = observations.changed() => {
                if result.is_err() { break; }
                let Some(reading) = *observations.borrow_and_update() else {
                    tracing::error!("assessment monitor freshness unknown");
                    continue;
                };
                if !reading.refresh(Instant::now(), &mut last, &mut expires) {
                    continue;
                }
                if reading.count > 0 {
                    tracing::error!(count = reading.count, oldest_seconds = reading.oldest_seconds, observed_at = %reading.observed_at, "assessment finalization overdue");
                } else {
                    tracing::debug!(count = reading.count, oldest_seconds = reading.oldest_seconds, observed_at = %reading.observed_at, "assessment monitor current");
                }
            }
            _ = tokio::time::sleep_until(expires.into()) => {
                tracing::error!("assessment monitor freshness unknown");
                expires = Instant::now() + Duration::from_secs(120);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_or_older_samples_cannot_refresh_monitor_health() {
        let sent = Instant::now();
        let observed_at = jiff::Timestamp::now();
        let reading = Observation {
            sent,
            observed_at,
            count: 0,
            oldest_seconds: 0,
        };
        let mut last = None;
        let mut expires = sent;
        assert!(reading.refresh(sent, &mut last, &mut expires));
        let deadline = expires;
        let older = Observation {
            sent: sent + Duration::from_secs(1),
            observed_at: observed_at - jiff::SignedDuration::from_secs(1),
            ..reading
        };
        assert!(!older.refresh(older.sent, &mut last, &mut expires));
        let delayed = Observation {
            observed_at: observed_at + jiff::SignedDuration::from_secs(1),
            ..reading
        };
        assert!(!delayed.refresh(deadline, &mut last, &mut expires));
        assert_eq!(expires, deadline);
        assert_eq!(last, Some(observed_at));
    }
}
