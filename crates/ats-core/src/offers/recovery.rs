//! Recovery of lost offer emails (offers spec §7.8; ADR 0008 §2, the sweeper): a row whose queue
//! task is gone, after every attempt went to lock timeouts, database errors or a held row, is
//! enqueued again. Nothing here writes a row, so the limit of sends stays with the row and the
//! claim of [`super::delivery`] keeps one send at a time. A row that keeps failing before its
//! claim uses no attempt and has no end, so a lost row that is long overdue is logged as an error.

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
/// A row lost at this age has outlived several recoveries.
const OVERDUE_AGE: Duration = Duration::from_secs(60 * 60);
/// How many rows one transaction reads and enqueues.
const BATCH: i64 = 100;

/// Organization IDs only; each organization is then read in its own scope.
const ORGANIZATIONS: &str = "\
SELECT DISTINCT organization_id FROM offer_emails
WHERE status IN ('pending', 'sending') AND created_at <= to_timestamp($1::float8 / 1000000)
  AND (status = 'pending' OR claimed_until <= clock_timestamp())
ORDER BY organization_id";

/// One batch of due rows, after the row `($3, $4)`.
const DUE: &str = "\
SELECT id, (extract(epoch FROM created_at) * 1000000)::bigint AS created_at FROM offer_emails
WHERE /*tenant*/organization_id = $1
  AND status IN ('pending', 'sending') AND created_at <= to_timestamp($2::float8 / 1000000)
  AND (status = 'pending' OR claimed_until <= clock_timestamp())
  AND ($3::bigint IS NULL OR (created_at, id) > (timestamptz 'epoch' + $3 * interval '1 microsecond', $4))
ORDER BY created_at, id
LIMIT $5";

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

/// Enqueues `offers.email` again for every old, undelivered row that has no live task, and
/// returns the IDs of those that are overdue. An organization that fails does not hold the
/// others; the run then reports the failure.
pub async fn recover(
    pool: &PgPool,
    clock: &dyn Clock,
    queue: &dyn OfferEmailQueue,
    lock_timeout: Duration,
) -> Result<Vec<Uuid>, DbError> {
    let now = clock.now();
    let before = |age| {
        now.checked_sub(age)
            .map(|at| at.as_microsecond())
            .map_err(|_| DbError::Query("offer email recovery timestamp out of range".into()))
    };
    let cutoffs = Cutoffs {
        due: before(RECOVERY_AGE)?,
        overdue: before(OVERDUE_AGE)?,
    };
    let mut tx = SystemTx::begin(pool).await?;
    let organizations: Vec<Uuid> = sqlx::query_scalar(ORGANIZATIONS)
        .bind(cutoffs.due)
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;
    let mut overdue = Vec::new();
    let mut failed = false;
    for organization_id in organizations {
        if recover_organization(
            pool,
            queue,
            lock_timeout,
            cutoffs,
            organization_id,
            &mut overdue,
        )
        .await
        .is_err()
        {
            failed = true;
        }
    }
    if failed {
        return Err(DbError::Query("offer email recovery incomplete".into()));
    }
    Ok(overdue)
}

/// The creation times, in microseconds, at or before which a row is due and overdue.
#[derive(Clone, Copy)]
struct Cutoffs {
    due: i64,
    overdue: i64,
}

/// Each batch commits on its own, so a failure keeps what earlier batches enqueued.
async fn recover_organization(
    pool: &PgPool,
    queue: &dyn OfferEmailQueue,
    lock_timeout: Duration,
    cutoffs: Cutoffs,
    organization_id: Uuid,
    overdue: &mut Vec<Uuid>,
) -> Result<(), DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(organization_id));
    let mut after: Option<(i64, Uuid)> = None;
    loop {
        let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
        let due: Vec<(Uuid, i64)> = sqlx::query_as(&tenant_sql(DUE))
            .bind(organization_id)
            .bind(cutoffs.due)
            .bind(after.map(|(at, _)| at))
            .bind(after.map(|(_, id)| id))
            .bind(BATCH)
            .fetch_all(tx.conn())
            .await?;
        let mut late = Vec::new();
        for &(email_id, created_at) in &due {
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
                if created_at <= cutoffs.overdue {
                    late.push(email_id);
                }
            }
        }
        tx.commit().await?;
        for email_id in late {
            tracing::error!(
                %organization_id,
                %email_id,
                "an offer email is overdue and its tasks keep failing"
            );
            overdue.push(email_id);
        }
        match due.last() {
            Some(&(id, created_at)) if due.len() == BATCH as usize => {
                after = Some((created_at, id));
            }
            _ => return Ok(()),
        }
    }
}
