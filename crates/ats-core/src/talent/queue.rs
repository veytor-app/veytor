//! The queues of the talent index jobs. Every input holds IDs only.
//!
//! The enqueue needs nothing but the writer's connection, so the function that writes the data
//! calls it and no caller can forget it (ADR 0012 section 1). It writes the row Underway's own
//! `enqueue_using` writes for a one-step job.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use sqlx::postgres::types::PgInterval;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId};
use crate::tenancy::TenantTx;

/// Underway queue that rebuilds one candidate's profile.
pub const REFRESH_QUEUE: &str = "talent.refresh_profile";
/// Underway queue that deletes what a candidate's ended grants left.
pub const PURGE_QUEUE: &str = "talent.purge";
/// Underway queue that enqueues the refreshes of a whole organization, batch by batch.
pub const BACKFILL_QUEUE: &str = "talent.backfill";
/// Underway queue of one organization's daily repair.
pub const MAINTAIN_QUEUE: &str = "talent.maintain_organization";

/// Underway queue of the rediscovery runs.
pub const REDISCOVERY_QUEUE: &str = "talent.rediscovery";

/// The run to execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RediscoveryInput {
    pub organization_id: Uuid,
    pub run_id: Uuid,
}

/// The candidate whose profile to rebuild. `attempt` counts the results this chain discarded, and
/// `refused` the times the rate limit refused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefreshInput {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub candidate_id: Uuid,
    #[serde(default)]
    pub attempt: u8,
    #[serde(default)]
    pub refused: u8,
}

/// The candidate whose talent data a purge checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeTalentInput {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub candidate_id: Uuid,
}

/// The next batch of a backfill: the candidates after `after`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackfillInput {
    pub organization_id: Uuid,
    pub index_version: i16,
    pub after: Option<Uuid>,
}

/// The organization to repair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintainInput {
    pub organization_id: Uuid,
}

/// The attempts of one task, and the backoff before its first retry.
const MAX_ATTEMPTS: i32 = 5;
const FIRST_RETRY_MS: i32 = 30_000;

/// Writes one task of `queue` on `connection`: it exists when the caller's transaction commits.
pub(crate) async fn enqueue<T: Serialize>(
    connection: &mut PgConnection,
    queue: &'static str,
    input: &T,
    delay: Duration,
) -> Result<(), DbError> {
    let job = serde_json::json!({
        "step_index": 0,
        "step_input": input,
        "job_id": Uuid::new_v4(),
    });
    let delay = PgInterval {
        months: 0,
        days: 0,
        microseconds: i64::try_from(delay.as_micros())
            .map_err(|_| DbError::Query("a task delay is out of range".into()))?,
    };
    // A producer may run before any worker registered the queue.
    sqlx::query("INSERT INTO underway.task_queue (name) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(queue)
        .execute(&mut *connection)
        .await?;
    sqlx::query(
        "INSERT INTO underway.task (id, task_queue_name, input, delay, retry_policy)
         VALUES ($1, $2, $3::jsonb, $4, ROW($5, $6, 900000, 2.0)::underway.task_retry_policy)",
    )
    .bind(Uuid::new_v4())
    .bind(queue)
    .bind(job.to_string())
    .bind(delay)
    .bind(MAX_ATTEMPTS)
    .bind(FIRST_RETRY_MS)
    .execute(connection)
    .await?;
    Ok(())
}

/// Enqueues the rebuild of a candidate's profile in the caller's transaction.
pub async fn enqueue_refresh(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    let input = RefreshInput {
        organization_id: tx.organization_id().as_uuid(),
        business_unit_id: unit.as_uuid(),
        candidate_id: candidate.as_uuid(),
        attempt: 0,
        refused: 0,
    };
    enqueue(tx.conn(), REFRESH_QUEUE, &input, Duration::ZERO).await
}

/// Enqueues the purge of a candidate's talent data in the caller's transaction.
pub async fn enqueue_purge(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    let input = PurgeTalentInput {
        organization_id: tx.organization_id().as_uuid(),
        business_unit_id: unit.as_uuid(),
        candidate_id: candidate.as_uuid(),
    };
    enqueue(tx.conn(), PURGE_QUEUE, &input, Duration::ZERO).await
}
