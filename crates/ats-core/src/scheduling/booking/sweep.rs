//! The sweep of scheduling links (interview scheduling spec §7.4, ADR 0023 A6): it sets `open`
//! links past their expiry to `expired` and `booked` links past their read cutoff to `completed`,
//! and enqueues again an invitation whose task is lost. Verification enforces both limits itself,
//! so a stopped sweep never extends a link.

use std::time::Duration;

use sqlx::PgPool;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::OrganizationId;
use crate::queue::{SchedulingInvitationInput, SchedulingInvitationQueue};
use crate::repo::{record_query, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// Organization IDs only; each organization is then swept in its own scope.
const ORGANIZATIONS: &str = "\
SELECT DISTINCT organization_id FROM scheduling_links WHERE status IN ('open', 'booked')
ORDER BY organization_id";

/// Both take their links in ID order and pass over one that another write holds: the next run
/// takes it, and no sweep waits in a cycle.
const EXPIRE: &str = "\
UPDATE scheduling_links SET status = 'expired', updated_at = now()
WHERE /*tenant*/organization_id = $1 AND id = ANY(ARRAY(
    SELECT l.id FROM scheduling_links l
    WHERE /*tenant*/l.organization_id = $1 AND l.status = 'open' AND l.expires_at <= now()
    ORDER BY l.id FOR UPDATE SKIP LOCKED))";

const COMPLETE: &str = "\
UPDATE scheduling_links SET status = 'completed', updated_at = now()
WHERE /*tenant*/organization_id = $1 AND id = ANY(ARRAY(
    SELECT l.id FROM scheduling_links l
    WHERE /*tenant*/l.organization_id = $1 AND l.status = 'booked' AND EXISTS (
        SELECT 1 FROM scheduled_events e
        WHERE e.organization_id = l.organization_id AND e.link_id = l.id
          AND e.status = 'confirmed' AND e.ends_at + INTERVAL '24 hours' < now())
    ORDER BY l.id FOR UPDATE SKIP LOCKED))";

/// Deliverable for 15 minutes, with no task that can still send it.
const LOST_INVITATIONS: &str = "\
SELECT l.id FROM scheduling_links l
WHERE /*tenant*/l.organization_id = $1 AND l.status IN ('open', 'booked')
  AND l.updated_at <= now() - INTERVAL '15 minutes'
  AND (l.invitation_delivery = 'pending'
       OR (l.invitation_delivery = 'sending' AND l.claimed_until <= clock_timestamp()))
  AND NOT EXISTS (SELECT 1 FROM underway.task t
      WHERE t.task_queue_name = 'scheduling.invitation'
        AND t.input -> 'step_input' = jsonb_build_object('organization_id', $1::uuid, 'link_id', l.id)
        AND (t.state = 'pending' OR (t.state = 'in_progress'
             AND t.last_heartbeat_at IS NOT NULL
             AND (t.last_heartbeat_at + t.heartbeat > clock_timestamp()
                  OR (SELECT count(*) FROM underway.task_attempt a
                      WHERE a.task_queue_name = t.task_queue_name AND a.task_id = t.id)
                      < (t.retry_policy).max_attempts))))";

/// Sweeps every organization that has a live link, each in its own transaction. Without a
/// `queue`, no invitation is enqueued again. An organization that fails does not hold the others;
/// the run then reports the failure.
pub async fn sweep(
    pool: &PgPool,
    queue: Option<&dyn SchedulingInvitationQueue>,
    lock_timeout: Duration,
) -> Result<(), DbError> {
    let mut system = SystemTx::begin(pool).await?;
    record_query(ORGANIZATIONS);
    let organizations: Vec<Uuid> = sqlx::query_scalar(ORGANIZATIONS)
        .fetch_all(system.conn())
        .await?;
    system.commit().await?;
    let mut failed = false;
    for organization in organizations {
        if sweep_organization(pool, organization, queue, lock_timeout)
            .await
            .is_err()
        {
            failed = true;
        }
    }
    if failed {
        return Err(DbError::Query("scheduling sweep incomplete".into()));
    }
    Ok(())
}

async fn sweep_organization(
    pool: &PgPool,
    organization_id: Uuid,
    queue: Option<&dyn SchedulingInvitationQueue>,
    lock_timeout: Duration,
) -> Result<(), DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(organization_id));
    let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
    for statement in [EXPIRE, COMPLETE] {
        sqlx::query(&tenant_sql(statement))
            .bind(organization_id)
            .execute(tx.conn())
            .await?;
    }
    if let Some(queue) = queue {
        let lost: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(LOST_INVITATIONS))
            .bind(organization_id)
            .fetch_all(tx.conn())
            .await?;
        for link_id in lost {
            let input = SchedulingInvitationInput {
                organization_id,
                link_id,
            };
            queue.enqueue(tx.conn(), &input).await?;
        }
    }
    tx.commit().await
}
