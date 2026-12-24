//! `offers.email`: the delivery of one email of an offer (offers spec §7.8). The job carries IDs
//! only; `ats_core::offers::delivery` reads the rest under its locks.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ats_core::db::DbError;
use ats_core::offers::delivery::{self, Outcome, Settings};
use ats_core::queue::{OfferEmailInput, OfferEmailQueue};
use sqlx::{PgConnection, PgPool};
use underway::task::RetryPolicy;
use underway::{Job, To};

use crate::supervisor::Supervisor;

/// Queue name of the job that sends one email of an offer.
pub const EMAIL_JOB: &str = "offers.email";

/// Five sends are the row's own limit, counted at the claim; the spare attempts cover a delivery
/// that found another one holding the row.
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
pub struct OfferEmailProducer {
    job: Job<OfferEmailInput, ()>,
}

impl OfferEmailProducer {
    pub async fn build(pool: PgPool) -> Result<Self, underway::job::Error> {
        let job = Job::builder()
            .step(|_, _: OfferEmailInput| async move { To::done() })
            .retry_policy(retry_policy())
            .name(EMAIL_JOB)
            .pool(pool)
            .build()
            .await?;
        Ok(Self { job })
    }
}

impl OfferEmailQueue for OfferEmailProducer {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a OfferEmailInput,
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

/// Builds the job and hands it to `supervisor`. The step error is logged, so it is fixed text.
pub(crate) async fn add(
    supervisor: &mut Supervisor,
    pool: PgPool,
    settings: Settings,
) -> Result<(), crate::WorkerError> {
    let worker_pool = pool.clone();
    let settings = Arc::new(settings);
    let job = Job::builder()
        .step(move |_, input: OfferEmailInput| {
            let pool = worker_pool.clone();
            let settings = settings.clone();
            async move {
                match delivery::deliver(&pool, &settings, input).await {
                    Ok(Outcome::Retry | Outcome::Busy) | Err(_) => Err(
                        underway::task::Error::Retryable("an offer email needs a retry".into()),
                    ),
                    Ok(Outcome::Sent | Outcome::Skipped | Outcome::Failed | Outcome::Nothing) => {
                        To::done()
                    }
                }
            }
        })
        .retry_policy(retry_policy())
        .name(EMAIL_JOB)
        .pool(pool)
        .build()
        .await?;
    supervisor.add(EMAIL_JOB, &job);
    Ok(())
}
