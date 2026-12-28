//! The sweep of scheduling links (interview scheduling spec §7.4, ADR 0023 A6): it sets `open`
//! links past their expiry to `expired` and `booked` links past their read cutoff to `completed`,
//! and enqueues again an invitation whose task is lost. Verification enforces both limits itself,
//! so a stopped sweep never extends a link.

use std::time::Duration;

use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::OrganizationId;
use crate::queue::{
    CalendarSyncInput, CalendarSyncQueue, SchedulingInvitationInput, SchedulingInvitationQueue,
    SchedulingMessage, SchedulingMessageInput, SchedulingMessageQueue, SchedulingReminderQueue,
};
use crate::repo::{record_query, tenant_sql};
use crate::scheduling::booking::reminders;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// Organization IDs only; each organization is then swept in its own scope.
const ORGANIZATIONS: &str = "\
SELECT DISTINCT organization_id FROM scheduling_links WHERE status IN ('open', 'booked')
ORDER BY organization_id";

const EXPIRE: &str = "\
UPDATE scheduling_links SET status = 'expired', updated_at = now()
WHERE /*tenant*/organization_id = $1 AND status = 'open' AND expires_at <= now()";

const COMPLETE: &str = "\
UPDATE scheduling_links l SET status = 'completed', updated_at = now()
WHERE /*tenant*/l.organization_id = $1 AND l.status = 'booked' AND EXISTS (
    SELECT 1 FROM scheduled_events e
    WHERE e.organization_id = l.organization_id AND e.link_id = l.id AND e.status = 'confirmed'
      AND e.ends_at + INTERVAL '24 hours' < now())";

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

/// Organization IDs only, of the events with work left after their booking committed.
const EVENT_ORGANIZATIONS: &str = "\
SELECT DISTINCT organization_id FROM scheduled_events
WHERE calendar_sync IN ('pending', 'sending') OR confirmation_delivery IN ('pending', 'sending')
ORDER BY organization_id";

/// Due for 15 minutes, with no task that can still run it. A delayed task counts as one.
macro_rules! no_live_task {
    ($queue:literal) => {
        concat!(
            "NOT EXISTS (SELECT 1 FROM underway.task t
      WHERE t.task_queue_name = '",
            $queue,
            "'
        AND t.input -> 'step_input' ->> 'organization_id' = $1::uuid::text
        AND t.input -> 'step_input' ->> 'event_id' = e.id::text
        AND (t.state = 'pending' OR (t.state = 'in_progress'
             AND t.last_heartbeat_at IS NOT NULL
             AND (t.last_heartbeat_at + t.heartbeat > clock_timestamp()
                  OR (SELECT count(*) FROM underway.task_attempt a
                      WHERE a.task_queue_name = t.task_queue_name AND a.task_id = t.id)
                      < (t.retry_policy).max_attempts))))"
        )
    };
}

const LOST_SYNCS: &str = concat!(
    "SELECT e.id FROM scheduled_events e
WHERE /*tenant*/e.organization_id = $1
  AND (e.calendar_sync = 'pending'
       OR (e.calendar_sync = 'sending' AND e.sync_claimed_until <= $2::text::timestamptz))
  AND GREATEST(e.booked_at, e.cancelled_at, e.purge_requested_at, e.sync_claimed_until)
      <= $2::text::timestamptz - INTERVAL '15 minutes'
  AND ",
    no_live_task!("scheduling.calendar_sync")
);

/// Only the confirmation has a column: a change message is its task.
const LOST_CONFIRMATIONS: &str = concat!(
    "SELECT e.id FROM scheduled_events e
WHERE /*tenant*/e.organization_id = $1
  AND e.sync_operation = 'create' AND e.calendar_sync IN ('synced', 'failed')
  AND e.purge_requested_at IS NULL
  AND (e.confirmation_delivery = 'pending'
       OR (e.confirmation_delivery = 'sending'
           AND e.confirmation_claimed_until <= $2::text::timestamptz))
  AND GREATEST(e.booked_at, e.confirmation_claimed_until)
      <= $2::text::timestamptz - INTERVAL '15 minutes'
  AND ",
    no_live_task!("scheduling.confirmation")
);

/// The reads of the event sweep over rows that are not settled, for the test of their index.
#[doc(hidden)]
pub const UNSETTLED_EVENT_QUERIES: [&str; 2] = [EVENT_ORGANIZATIONS, LOST_SYNCS];

/// A claimed confirmation of an event that was then cancelled or erased: nothing is left to
/// confirm, so it ends instead of being queued again. Due as a lost one is.
const DEAD_CONFIRMATIONS: &str = concat!(
    "UPDATE scheduled_events e
SET confirmation_delivery = 'skipped', confirmation_channel = NULL,
    confirmation_claim_token = NULL, confirmation_claimed_until = NULL
WHERE /*tenant*/e.organization_id = $1
  AND (e.status = 'cancelled' OR e.purge_requested_at IS NOT NULL)
  AND e.confirmation_delivery = 'sending'
  AND e.confirmation_claimed_until <= $2::text::timestamptz - INTERVAL '15 minutes'
  AND ",
    no_live_task!("scheduling.confirmation")
);

/// Where the sweeps enqueue again. Without `invitations` or `reminders`, mail cannot be sent
/// and that work stays where it is.
pub struct SweepQueues<'a> {
    pub invitations: Option<&'a dyn SchedulingInvitationQueue>,
    pub syncs: &'a dyn CalendarSyncQueue,
    pub messages: &'a dyn SchedulingMessageQueue,
    pub reminders: Option<&'a dyn SchedulingReminderQueue>,
}

/// One run of the scheduled sweep: links, events, then reminders. A sweep that fails does not
/// hold the ones after it; the run then reports the failure.
pub async fn run_all(
    pool: &PgPool,
    queues: SweepQueues<'_>,
    now: Timestamp,
    lock_timeout: Duration,
) -> Result<(), DbError> {
    let links = sweep(pool, queues.invitations, lock_timeout).await;
    let events = sweep_events(pool, queues.syncs, queues.messages, now, lock_timeout).await;
    let reminders = match queues.reminders {
        Some(queue) => reminders::sweep(pool, queue, now, lock_timeout).await,
        None => Ok(()),
    };
    links.and(events).and(reminders)
}

/// Enqueues again the calendar sync and the confirmation of an event whose task is lost, and
/// ends the confirmation that no longer has an interview to confirm, one organization at a
/// time. `now` is the reading of the clock that wrote the claims.
pub async fn sweep_events(
    pool: &PgPool,
    syncs: &dyn CalendarSyncQueue,
    messages: &dyn SchedulingMessageQueue,
    now: Timestamp,
    lock_timeout: Duration,
) -> Result<(), DbError> {
    let mut system = SystemTx::begin(pool).await?;
    record_query(EVENT_ORGANIZATIONS);
    let organizations: Vec<Uuid> = sqlx::query_scalar(EVENT_ORGANIZATIONS)
        .fetch_all(system.conn())
        .await?;
    system.commit().await?;
    let mut failed = false;
    for organization_id in organizations {
        let swept = async {
            let scope = TenantScope::new(OrganizationId::from_uuid(organization_id));
            let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
            let lost: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(LOST_SYNCS))
                .bind(organization_id)
                .bind(now.to_string())
                .fetch_all(tx.conn())
                .await?;
            for event_id in lost {
                let input = CalendarSyncInput {
                    organization_id,
                    event_id,
                };
                syncs.enqueue(tx.conn(), &input).await?;
            }
            sqlx::query(&tenant_sql(DEAD_CONFIRMATIONS))
                .bind(organization_id)
                .bind(now.to_string())
                .execute(tx.conn())
                .await?;
            let lost: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(LOST_CONFIRMATIONS))
                .bind(organization_id)
                .bind(now.to_string())
                .fetch_all(tx.conn())
                .await?;
            for event_id in lost {
                let input = SchedulingMessageInput {
                    organization_id,
                    event_id,
                    message: SchedulingMessage::Confirmation,
                };
                messages.enqueue(tx.conn(), &input).await?;
            }
            tx.commit().await
        };
        if swept.await.is_err() {
            failed = true;
        }
    }
    if failed {
        return Err(DbError::Query("scheduling sweep incomplete".into()));
    }
    Ok(())
}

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
