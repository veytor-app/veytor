//! Sends the queued [`GoogleIndexingNotify`] messages (spec §8.3).

use std::sync::Arc;

use ats_core::jobs::indexing::google::{IndexingClient, IndexingError};
use ats_core::jobs::indexing::{
    GOOGLE_INDEXING_QUEUE, GoogleIndexingNotify, IndexingAction, is_public, retry_policy,
};
use sqlx::PgPool;
use underway::{Job, To};

use crate::WorkerError;

/// The job of [`GOOGLE_INDEXING_QUEUE`].
pub type GoogleIndexingJob = Job<GoogleIndexingNotify, ()>;

/// Sends one notification, unless the job's state has moved past it. Only
/// [`IndexingError::Retry`] is an error: a refusal ends the message with a log line.
async fn notify(
    pool: &PgPool,
    client: Option<&dyn IndexingClient>,
    input: &GoogleIndexingNotify,
) -> Result<(), IndexingError> {
    let job_id = input.job_id;
    let Some(client) = client else {
        tracing::info!(%job_id, "Google Indexing is disabled; nothing is sent");
        return Ok(());
    };
    let public = is_public(pool, input)
        .await
        .map_err(|_| IndexingError::Retry)?;
    if public != (input.action == IndexingAction::Updated) {
        tracing::info!(%job_id, "the job's state changed since this notification; skipped");
        return Ok(());
    }
    match client.publish(&input.url, input.action).await {
        Err(IndexingError::Refused) => {
            tracing::warn!(%job_id, "Google refused the indexing notification; not retried");
            Ok(())
        }
        sent => sent,
    }
}

/// Builds the job on `pool`. Without a client, the setting is off and every message is a no-op.
pub async fn google_indexing_job(
    pool: PgPool,
    client: Option<Arc<dyn IndexingClient>>,
) -> Result<GoogleIndexingJob, WorkerError> {
    let read_pool = pool.clone();
    Ok(Job::builder()
        .step(move |_, input: GoogleIndexingNotify| {
            let (pool, client) = (read_pool.clone(), client.clone());
            async move {
                notify(&pool, client.as_deref(), &input)
                    .await
                    .map_err(|error| underway::task::Error::Retryable(error.to_string()))?;
                To::done()
            }
        })
        .retry_policy(retry_policy())
        .name(GOOGLE_INDEXING_QUEUE)
        .pool(pool)
        .build()
        .await?)
}
