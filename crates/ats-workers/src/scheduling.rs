//! `scheduling.invitation`, the delivery of a scheduling link's invitation, and
//! `scheduling.sweep`, the expiry of links (interview scheduling spec §7.4). The jobs carry IDs
//! only; `ats_core::scheduling::booking` reads the rest under its locks.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ats_core::db::DbError;
use ats_core::queue::{SchedulingInvitationInput, SchedulingInvitationQueue};
use ats_core::scheduling::booking::delivery::{self, Outcome, Settings};
use ats_core::scheduling::booking::sweep;
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use underway::task::RetryPolicy;
use underway::{Job, To};

use crate::supervisor::Supervisor;

/// Queue name of the job that sends one invitation.
pub const INVITATION_JOB: &str = "scheduling.invitation";
/// Queue name of the sweep of scheduling links.
pub const SWEEP_JOB: &str = "scheduling.sweep";
/// The spec asks for at least every 15 minutes.
const SWEEP_SCHEDULE: &str = "0 */5 * * * *[UTC]";

/// How long the sweep waits for a lock where no mail setting says.
pub(crate) const SWEEP_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// Five sends are the link's own limit, counted at the claim; the spare attempts cover a delivery
/// that found another one holding the link.
fn retry_policy() -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(8)
        .initial_interval_ms(30_000)
        .max_interval_ms(900_000)
        .backoff_coefficient(2.0)
        .build()
}

/// The producer side, on the caller's transaction. Its job is never started: it only gives each
/// task its queue and retry policy.
#[derive(Clone)]
pub struct InvitationProducer {
    job: Job<SchedulingInvitationInput, ()>,
}

impl InvitationProducer {
    pub async fn build(pool: PgPool) -> Result<Self, underway::job::Error> {
        let job = Job::builder()
            .step(|_, _: SchedulingInvitationInput| async move { To::done() })
            .retry_policy(retry_policy())
            .name(INVITATION_JOB)
            .pool(pool)
            .build()
            .await?;
        Ok(Self { job })
    }
}

impl SchedulingInvitationQueue for InvitationProducer {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a SchedulingInvitationInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.job
                .enqueue_using(connection, input)
                .await
                .map_err(|error| DbError::Query(Box::new(error)))?;
            Ok(())
        })
    }
}

/// Builds the invitation job and hands it to `supervisor`. The step error is logged, so it is
/// fixed text.
pub(crate) async fn add_invitation(
    supervisor: &mut Supervisor,
    pool: PgPool,
    settings: Settings,
) -> Result<(), crate::WorkerError> {
    let worker_pool = pool.clone();
    let settings = Arc::new(settings);
    let job = Job::builder()
        .step(move |_, input: SchedulingInvitationInput| {
            let pool = worker_pool.clone();
            let settings = settings.clone();
            async move {
                match delivery::deliver(&pool, &settings, input).await {
                    Ok(Outcome::Retry | Outcome::Busy) | Err(_) => {
                        Err(underway::task::Error::Retryable(
                            "a scheduling invitation needs a retry".into(),
                        ))
                    }
                    Ok(Outcome::Sent | Outcome::Failed | Outcome::Nothing) => To::done(),
                }
            }
        })
        .retry_policy(retry_policy())
        .name(INVITATION_JOB)
        .pool(pool)
        .build()
        .await?;
    supervisor.add(INVITATION_JOB, &job);
    Ok(())
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Sweep {}

/// Adds the sweep and its schedule. It enqueues lost invitations again only where they can be
/// sent.
pub(crate) async fn add_sweep(
    supervisor: &mut Supervisor,
    pool: PgPool,
    invitations: bool,
    lock_timeout: Duration,
) -> Result<(), crate::WorkerError> {
    let worker_pool = pool.clone();
    let producer = if invitations {
        Some(InvitationProducer::build(pool.clone()).await?)
    } else {
        None
    };
    let job = Job::builder()
        .step(move |_, Sweep {}| {
            let pool = worker_pool.clone();
            let producer = producer.clone();
            async move {
                let queue = producer
                    .as_ref()
                    .map(|producer| producer as &dyn SchedulingInvitationQueue);
                sweep::sweep(&pool, queue, lock_timeout)
                    .await
                    .map_err(|_| {
                        underway::task::Error::Retryable(
                            "the scheduling sweep needs a retry".into(),
                        )
                    })?;
                To::done()
            }
        })
        .name(SWEEP_JOB)
        .pool(pool)
        .build()
        .await?;
    let schedule = SWEEP_SCHEDULE
        .parse()
        .map_err(|_| crate::WorkerError::Schedule)?;
    job.schedule(&schedule, &Sweep {}).await?;
    supervisor.add(SWEEP_JOB, &job);
    Ok(())
}
