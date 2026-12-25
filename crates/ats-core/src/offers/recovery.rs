//! Recovery of lost offer emails (offers spec §7.8; ADR 0008 §2, the sweeper): a row whose queue
//! task is gone, after every attempt went to lock timeouts, database errors or a held row, is
//! enqueued again. Nothing here writes a row, so the limit of sends stays with the row and the
//! claim of [`super::delivery`] keeps one send at a time.

use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

use crate::ai::Clock;
use crate::db::DbError;
use crate::ids::OrganizationId;
use crate::queue::{OfferEmailInput, OfferEmailQueue};
use crate::repo::tenant_sql;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// A younger row still has its first task.
const RECOVERY_AGE: Duration = Duration::from_secs(15 * 60);

/// Organization IDs only; each organization is then read in its own scope.
const ORGANIZATIONS: &str = "\
SELECT DISTINCT organization_id FROM offer_emails
WHERE status IN ('pending', 'sending') AND created_at <= to_timestamp($1::float8 / 1000000)
  AND (status = 'pending' OR claimed_until <= clock_timestamp())
ORDER BY organization_id";

const DUE: &str = "\
SELECT id FROM offer_emails
WHERE /*tenant*/organization_id = $1
  AND status IN ('pending', 'sending') AND created_at <= to_timestamp($2::float8 / 1000000)
  AND (status = 'pending' OR claimed_until <= clock_timestamp())
ORDER BY created_at, id";

/// Whether no task of `offers.email` can still deliver the row: none waits, and none runs or will
/// be retried.
const LOST: &str = "\
SELECT NOT EXISTS (SELECT 1 FROM underway.task t
    WHERE t.task_queue_name = 'offers.email'
    AND t.input -> 'step_input' = jsonb_build_object('organization_id', $1::uuid, 'email_id', $2::uuid)
    AND (t.state = 'pending' OR (t.state = 'in_progress'
         AND t.last_heartbeat_at IS NOT NULL
         AND (t.last_heartbeat_at + t.heartbeat > clock_timestamp()
              OR (SELECT count(*) FROM underway.task_attempt a
                  WHERE a.task_queue_name = t.task_queue_name AND a.task_id = t.id)
                  < (t.retry_policy).max_attempts))))";

/// Enqueues `offers.email` again for every old, undelivered row that has no live task. An
/// organization that fails does not hold the others; the run then reports the failure.
pub async fn recover(
    pool: &PgPool,
    clock: &dyn Clock,
    queue: &dyn OfferEmailQueue,
    lock_timeout: Duration,
) -> Result<(), DbError> {
    let cutoff = clock
        .now()
        .checked_sub(RECOVERY_AGE)
        .map_err(|_| DbError::Query("offer email recovery timestamp out of range".into()))?
        .as_microsecond();
    let mut tx = SystemTx::begin(pool).await?;
    let organizations: Vec<Uuid> = sqlx::query_scalar(ORGANIZATIONS)
        .bind(cutoff)
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;
    let mut failed = false;
    for organization_id in organizations {
        if recover_organization(pool, queue, lock_timeout, cutoff, organization_id)
            .await
            .is_err()
        {
            failed = true;
        }
    }
    if failed {
        return Err(DbError::Query("offer email recovery incomplete".into()));
    }
    Ok(())
}

async fn recover_organization(
    pool: &PgPool,
    queue: &dyn OfferEmailQueue,
    lock_timeout: Duration,
    cutoff: i64,
    organization_id: Uuid,
) -> Result<(), DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(organization_id));
    let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
    let due: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(DUE))
        .bind(organization_id)
        .bind(cutoff)
        .fetch_all(tx.conn())
        .await?;
    for email_id in due {
        let lost: bool = sqlx::query_scalar(LOST)
            .bind(organization_id)
            .bind(email_id)
            .fetch_one(tx.conn())
            .await?;
        if lost {
            let input = OfferEmailInput {
                organization_id,
                email_id,
            };
            queue.enqueue(tx.conn(), &input).await?;
        }
    }
    tx.commit().await
}
