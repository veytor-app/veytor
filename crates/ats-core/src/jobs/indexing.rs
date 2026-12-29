//! Telling Google's Indexing API that a job page appeared, changed, or went away (spec §8.3).
//!
//! A change of a job's public state enqueues one [`GoogleIndexingNotify`] in its own
//! transaction, so the message commits and rolls back with the change. The message says only
//! what happened: before calling Google, the worker reads the job's public state as it is then,
//! so a late message never publishes a closed job or removes an open one.

pub mod google;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};
use underway::task::RetryPolicy;
use underway::{Job, To};
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId, OrganizationId};
use crate::repo::{job_public, tenant_sql};
use crate::tenancy::{PublicReadTx, TenantTx};

/// Underway queue of the notifications.
pub const GOOGLE_INDEXING_QUEUE: &str = "jobs.google_indexing_notify";

/// What Google is told about a page: the `type` of its `urlNotifications:publish`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexingAction {
    #[serde(rename = "URL_UPDATED")]
    Updated,
    #[serde(rename = "URL_DELETED")]
    Deleted,
}

/// One notification. It names the job, so the worker can read its current state; no personal
/// data is carried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoogleIndexingNotify {
    pub organization_id: Uuid,
    pub job_id: Uuid,
    pub url: String,
    pub action: IndexingAction,
}

/// Retries of a notification that Google did not take for now, such as an exhausted quota:
/// after 1, 4, 16 and 64 minutes, then every 6 hours, for about a day in all.
pub fn retry_policy() -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(8)
        .initial_interval_ms(60_000)
        .max_interval_ms(21_600_000)
        .backoff_coefficient(4.0)
        .build()
}

type Enqueue<'a> = Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;

/// Transactional producer of [`GOOGLE_INDEXING_QUEUE`]. The caller keeps its transaction.
pub trait IndexingQueue: Send + Sync {
    /// Enqueues every input with a number of statements that does not grow with them.
    fn enqueue_all<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        inputs: &'a [GoogleIndexingNotify],
    ) -> Enqueue<'a>;
}

/// The producer on the Underway queue. Its job is never started: it only enqueues.
pub struct IndexingProducer {
    job: Job<GoogleIndexingNotify, ()>,
}

fn queue_error(error: impl std::error::Error + Send + Sync + 'static) -> DbError {
    DbError::Query(Box::new(error))
}

impl IndexingProducer {
    /// Registers the queue.
    pub async fn build(pool: PgPool) -> Result<Self, DbError> {
        let job = Job::builder()
            .step(|_, _: GoogleIndexingNotify| async move { To::done() })
            .retry_policy(retry_policy())
            .name(GOOGLE_INDEXING_QUEUE)
            .pool(pool)
            .build()
            .await
            .map_err(queue_error)?;
        Ok(Self { job })
    }
}

impl IndexingQueue for IndexingProducer {
    fn enqueue_all<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        inputs: &'a [GoogleIndexingNotify],
    ) -> Enqueue<'a> {
        type State = <Job<GoogleIndexingNotify, ()> as underway::Task>::Input;
        Box::pin(async move {
            // Underway batches tasks but not jobs, so this builds the state that `Job::enqueue`
            // would: the first step, with a new job run ID.
            let states = inputs
                .iter()
                .map(|input| {
                    serde_json::from_value::<State>(serde_json::json!({
                        "step_input": input,
                        "step_index": 0,
                        "job_id": Uuid::new_v4(),
                    }))
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(queue_error)?;
            self.job
                .queue()
                .enqueue_multi(connection, &self.job, &states)
                .await
                .map_err(queue_error)?;
            Ok(())
        })
    }
}

/// Whether the job of `input` has a public page now: it is open and its unit is not archived.
pub async fn is_public(pool: &PgPool, input: &GoogleIndexingNotify) -> Result<bool, DbError> {
    let organization = OrganizationId::from_uuid(input.organization_id);
    let mut tx = PublicReadTx::begin(pool, organization).await?;
    let job = job_public::get_open(&mut tx, JobId::from_uuid(input.job_id)).await?;
    Ok(job.is_some())
}

const ORGANIZATION_SLUG: &str = "SELECT slug FROM organizations WHERE /*tenant*/id = $1";

const OPEN_JOBS_OF_UNIT: &str = "SELECT id FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND status = 'open'";

/// What a state change enqueues with. The default enqueues nothing, which is what a deployment
/// without `PUBLIC_ORIGIN` does: it has no address to give Google.
#[derive(Clone, Default)]
pub struct Indexing(Option<Arc<Target>>);

struct Target {
    public_origin: String,
    queue: Arc<dyn IndexingQueue>,
}

impl std::fmt::Debug for Indexing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Indexing")
            .field("enabled", &self.0.is_some())
            .finish()
    }
}

impl Indexing {
    pub fn new(public_origin: String, queue: Arc<dyn IndexingQueue>) -> Self {
        Self(Some(Arc::new(Target {
            public_origin,
            queue,
        })))
    }

    /// Enqueues one notification about the page of `job`, in the transaction of `tx`.
    pub async fn job(
        &self,
        tx: &mut TenantTx,
        job: JobId,
        action: IndexingAction,
    ) -> Result<(), DbError> {
        self.enqueue(tx, &[job.as_uuid()], action).await
    }

    /// Enqueues one notification for each open job of `unit`, for its archiving and its return.
    pub async fn unit_jobs(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        action: IndexingAction,
    ) -> Result<(), DbError> {
        if self.0.is_none() {
            return Ok(());
        }
        let organization = tx.organization_id().as_uuid();
        let jobs: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(OPEN_JOBS_OF_UNIT))
            .bind(organization)
            .bind(unit.as_uuid())
            .fetch_all(tx.conn())
            .await?;
        self.enqueue(tx, &jobs, action).await
    }

    async fn enqueue(
        &self,
        tx: &mut TenantTx,
        jobs: &[Uuid],
        action: IndexingAction,
    ) -> Result<(), DbError> {
        let Some(target) = &self.0 else {
            return Ok(());
        };
        if jobs.is_empty() {
            return Ok(());
        }
        let organization_id = tx.organization_id().as_uuid();
        let slug: String = sqlx::query_scalar(&tenant_sql(ORGANIZATION_SLUG))
            .bind(organization_id)
            .fetch_one(tx.conn())
            .await?;
        let inputs: Vec<_> = jobs
            .iter()
            .map(|&job_id| GoogleIndexingNotify {
                organization_id,
                job_id,
                url: format!("{}/careers/{slug}/jobs/{job_id}", target.public_origin),
                action,
            })
            .collect();
        target.queue.enqueue_all(tx.conn(), &inputs).await
    }
}
