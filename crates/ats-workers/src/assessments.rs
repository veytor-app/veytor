//! Assessment delivery and deadline recovery use independent scheduled jobs.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;

use ats_core::assessments::{
    credential::AssessmentLinkKey,
    delivery::{Delivery, Outcome, Route},
    jobs::{self, Producer},
};
use ats_core::db::DbError;
use ats_core::queue::{AssessmentFinalization, AssessmentInvitation};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use underway::{Job, To, task::Error};

use crate::{WorkerError, supervisor::Supervisor};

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
    timeout: Duration,
) -> Result<watch::Receiver<Option<Observation>>, WorkerError> {
    let producer = Arc::new(Producer::build(pool.clone()).await?);
    let mail = mail.map(Arc::new);
    let worker_pool = pool.clone();
    let queue = producer.clone();
    let finalize = Job::builder()
        .step(move |_, input: AssessmentFinalization| {
            let pool = worker_pool.clone();
            let producer = queue.clone();
            async move {
                producer
                    .run_finalization(&pool, input, timeout)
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
    let sweep = Job::builder()
        .step(move |_, _: Tick| {
            let pool = worker_pool.clone();
            let producer = producer.clone();
            let mail = mail.clone();
            async move {
                let mut failed = false;
                for org in jobs::organizations(&pool).await.map_err(retry)? {
                    failed |= jobs::sweep(&pool, org, timeout).await.is_err();
                    if let Some(mail) = &mail {
                        failed |= mail
                            .delivery(&pool)
                            .recover(org, producer.as_ref())
                            .await
                            .is_err();
                    }
                }
                if failed {
                    return Err(Error::Retryable("assessment sweep needs retry".into()));
                }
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
                let sent = Instant::now();
                let reading = jobs::overdue(&pool).await;
                match reading {
                    Ok((observed_at, count, oldest_seconds)) => {
                        health.send_replace(Some(Observation {
                            sent,
                            observed_at,
                            count,
                            oldest_seconds,
                        }));
                    }
                    Err(error) => {
                        health.send_replace(None);
                        return Err(retry(error));
                    }
                }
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
