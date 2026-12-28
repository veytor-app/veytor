//! The candidate data of interview booking (interview scheduling spec §7.10): export and
//! erasure.

use jiff::Timestamp;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::ScheduledEventId;
use crate::privacy::ExportAudience;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::{self, from_micros, tenant_sql};
use crate::storage::{BoxFuture, ObjectKey};
use crate::tenancy::TenantTx;

pub(crate) struct Interviews;

pub(crate) static PROVIDER: Interviews = Interviews;

const LINKS: &str = "\
SELECT l.id, j.title AS job_title, l.title, l.duration_minutes, l.status, l.cancel_reason,
       l.invitation_channel, (extract(epoch FROM l.created_at) * 1000000)::bigint AS created_at
FROM scheduling_links l
JOIN jobs j ON j.organization_id = l.organization_id
    AND j.business_unit_id = l.business_unit_id AND j.id = l.job_id
WHERE /*tenant*/l.organization_id = $1 AND l.business_unit_id = $2 AND l.candidate_id = $3
ORDER BY l.created_at, l.id";

const EVENTS: &str = "\
SELECT e.id, e.link_id, u.display_name AS interviewer, e.status, e.cancel_reason,
       e.candidate_time_zone, e.reminder_channel, e.confirmation_channel,
       (extract(epoch FROM e.starts_at) * 1000000)::bigint AS starts_at,
       (extract(epoch FROM e.ends_at) * 1000000)::bigint AS ends_at,
       (extract(epoch FROM e.booked_at) * 1000000)::bigint AS booked_at,
       (extract(epoch FROM e.cancelled_at) * 1000000)::bigint AS cancelled_at
FROM scheduled_events e
JOIN users u ON u.organization_id = e.organization_id AND u.id = e.interviewer_user_id
WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2 AND e.candidate_id = $3
ORDER BY e.booked_at, e.id";

/// The reminders that reached the candidate.
const REMINDERS: &str = "\
SELECT r.event_id, r.offset_kind, r.channel,
       (extract(epoch FROM r.sent_at) * 1000000)::bigint AS sent_at
FROM scheduled_event_reminders r
JOIN scheduled_events e ON e.organization_id = r.organization_id AND e.id = r.event_id
WHERE /*tenant*/r.organization_id = $1 AND e.business_unit_id = $2 AND e.candidate_id = $3
  AND r.recipient = 'candidate' AND r.status = 'sent'
ORDER BY r.sent_at, r.id";

const ERASE_LINKS: &str = "\
UPDATE scheduling_links
SET status = CASE WHEN status IN ('open', 'booked') THEN 'cancelled' ELSE status END,
    cancel_reason =
        CASE WHEN status IN ('open', 'booked') THEN 'candidate_erased' ELSE cancel_reason END,
    title = NULL, sent_to_digest = NULL, claim_token = NULL,
    updated_at = $4::text::timestamptz
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";

/// The order every transaction of this epic locks events in (ADR 0023 A4).
const LOCK_EVENTS: &str = "\
SELECT id FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
ORDER BY id FOR UPDATE";

/// Cancels what has not ended, forgets the zone and the number, and starts the purge of every
/// provider event that exists or may exist. The claim's deadline stays: a purge waits for a
/// create that is still running. An event whose create was never attempted has nothing to
/// remove: the first generation of the create with no attempt. A create that was queued again
/// has a later generation, and an earlier one may have reached the provider.
const ERASE_EVENTS: &str = "\
WITH old AS (
    SELECT id, status = 'confirmed' AND ends_at > $4::text::timestamptz AS live,
           NOT (sync_attempts = 0 AND provider_event_id IS NULL AND (
                (sync_operation = 'create' AND calendar_sync IN ('pending', 'failed')
                    AND sync_generation = 1)
                OR (sync_operation = 'delete' AND calendar_sync = 'synced'
                    AND calendar_sync_reason IS NULL))) AS written
    FROM scheduled_events
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
)
UPDATE scheduled_events e
SET status = CASE WHEN old.live THEN 'cancelled' ELSE e.status END,
    cancel_reason = CASE WHEN old.live THEN 'candidate_erased' ELSE e.cancel_reason END,
    cancelled_at = CASE WHEN old.live THEN $4::text::timestamptz ELSE e.cancelled_at END,
    candidate_time_zone = NULL,
    reminder_destination = NULL,
    purge_requested_at = CASE WHEN old.written THEN $4::text::timestamptz END,
    sync_operation = CASE WHEN old.written THEN 'purge' ELSE 'delete' END,
    calendar_sync = CASE WHEN old.written THEN 'pending' ELSE 'synced' END,
    calendar_sync_reason = NULL,
    sync_generation = e.sync_generation + 1,
    sync_attempts = 0,
    sync_claim_token = NULL,
    confirmation_delivery = CASE
        WHEN e.confirmation_delivery = 'pending' THEN 'skipped' ELSE e.confirmation_delivery
    END
FROM old
WHERE e.organization_id = $1 AND e.id = old.id
RETURNING e.id, old.live";

const LOCK_REMINDERS: &str = "\
SELECT r.id FROM scheduled_event_reminders r
JOIN scheduled_events e ON e.organization_id = r.organization_id AND e.id = r.event_id
WHERE /*tenant*/r.organization_id = $1 AND e.business_unit_id = $2 AND e.candidate_id = $3
ORDER BY r.id FOR UPDATE OF r";

const SKIP_REMINDERS: &str = "\
UPDATE scheduled_event_reminders r
SET status = 'skipped', outcome_code = 'candidate_erased', claim_token = NULL,
    claimed_until = NULL
FROM scheduled_events e
WHERE /*tenant*/r.organization_id = $1 AND e.organization_id = r.organization_id
  AND e.id = r.event_id AND e.business_unit_id = $2 AND e.candidate_id = $3
  AND r.status IN ('pending', 'sending')";

const PENDING_PURGES: &str = "\
SELECT id FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND calendar_sync = 'pending' AND purge_requested_at IS NOT NULL
ORDER BY id";

/// The events whose provider purge waits for its job.
pub(crate) async fn pending_purges(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
) -> Result<Vec<Uuid>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(PENDING_PURGES))
        .bind(organization_id.as_uuid())
        .bind(candidate.business_unit_id.as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .fetch_all(tx.conn())
        .await?)
}

#[derive(sqlx::FromRow)]
struct Link {
    id: Uuid,
    job_title: String,
    title: Option<String>,
    duration_minutes: i16,
    status: String,
    cancel_reason: Option<String>,
    invitation_channel: String,
    created_at: i64,
}

#[derive(sqlx::FromRow)]
struct Event {
    id: Uuid,
    link_id: Uuid,
    interviewer: String,
    status: String,
    cancel_reason: Option<String>,
    candidate_time_zone: Option<String>,
    reminder_channel: String,
    confirmation_channel: Option<String>,
    starts_at: i64,
    ends_at: i64,
    booked_at: i64,
    cancelled_at: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct Reminder {
    event_id: Uuid,
    offset_kind: String,
    channel: String,
    sent_at: Option<i64>,
}

fn instant(micros: i64) -> String {
    from_micros(micros).to_string()
}

async fn section(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
) -> Result<ExportSection, PrivacyError> {
    let organization = tx.organization_id().as_uuid();
    let unit = candidate.business_unit_id.as_uuid();
    let id = candidate.candidate_id.as_uuid();
    let links: Vec<Link> = sqlx::query_as(&tenant_sql(LINKS))
        .bind(organization)
        .bind(unit)
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(DbError::from)?;
    let events: Vec<Event> = sqlx::query_as(&tenant_sql(EVENTS))
        .bind(organization)
        .bind(unit)
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(DbError::from)?;
    let reminders: Vec<Reminder> = sqlx::query_as(&tenant_sql(REMINDERS))
        .bind(organization)
        .bind(unit)
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(DbError::from)?;
    let event = |event: &Event| {
        let sent: Vec<Value> = reminders
            .iter()
            .filter(|reminder| reminder.event_id == event.id)
            .map(|reminder| {
                json!({
                    "offset": reminder.offset_kind,
                    "channel": reminder.channel,
                    "sent_at": reminder.sent_at.map(instant),
                })
            })
            .collect();
        json!({
            "starts_at": instant(event.starts_at),
            "ends_at": instant(event.ends_at),
            "time_zone": event.candidate_time_zone,
            "interviewer": event.interviewer,
            "status": event.status,
            "cancelled_by": event.cancel_reason,
            "reminder_channel": event.reminder_channel,
            "confirmation_channel": event.confirmation_channel,
            "booked_at": instant(event.booked_at),
            "cancelled_at": event.cancelled_at.map(instant),
            "reminders_sent": sent,
        })
    };
    let interviews: Vec<Value> = links
        .iter()
        .map(|link| {
            let booked: Vec<Value> = events
                .iter()
                .filter(|booked| booked.link_id == link.id)
                .map(event)
                .collect();
            json!({
                "job_title": link.job_title,
                "title": link.title,
                "duration_minutes": link.duration_minutes,
                "status": link.status,
                "cancelled_by": link.cancel_reason,
                "invitation_channel": link.invitation_channel,
                "created_at": instant(link.created_at),
                "events": booked,
            })
        })
        .collect();
    Ok(Map::from_iter([(
        "interviews".to_owned(),
        Value::Array(interviews),
    )]))
}

async fn erase(tx: &mut TenantTx, candidate: &CandidateRef) -> Result<(), PrivacyError> {
    let organization = tx.organization_id().as_uuid();
    let unit = candidate.business_unit_id.as_uuid();
    let id = candidate.candidate_id.as_uuid();
    let at: Timestamp = candidate.at;
    sqlx::query(&tenant_sql(ERASE_LINKS))
        .bind(organization)
        .bind(unit)
        .bind(id)
        .bind(at.to_string())
        .execute(tx.conn())
        .await
        .map_err(DbError::from)?;
    sqlx::query(&tenant_sql(LOCK_EVENTS))
        .bind(organization)
        .bind(unit)
        .bind(id)
        .execute(tx.conn())
        .await
        .map_err(DbError::from)?;
    let events: Vec<(Uuid, bool)> = sqlx::query_as(&tenant_sql(ERASE_EVENTS))
        .bind(organization)
        .bind(unit)
        .bind(id)
        .bind(at.to_string())
        .fetch_all(tx.conn())
        .await
        .map_err(DbError::from)?;
    sqlx::query(&tenant_sql(LOCK_REMINDERS))
        .bind(organization)
        .bind(unit)
        .bind(id)
        .execute(tx.conn())
        .await
        .map_err(DbError::from)?;
    sqlx::query(&tenant_sql(SKIP_REMINDERS))
        .bind(organization)
        .bind(unit)
        .bind(id)
        .execute(tx.conn())
        .await
        .map_err(DbError::from)?;
    for (event, _) in events.into_iter().filter(|(_, cancelled)| *cancelled) {
        repo::audit_logs::append(
            tx,
            &NewAuditEntry {
                business_unit_id: Some(candidate.business_unit_id),
                actor: Actor::System,
                subject: Subject::Candidate(candidate.candidate_id),
                event: AuditEvent::SchedulingCancelled {
                    event_id: ScheduledEventId::from_uuid(event),
                    by: "erasure",
                },
                trace_id: None,
                occurred_at: at,
            },
        )
        .await?;
    }
    Ok(())
}

impl CandidateDataProvider for Interviews {
    fn tables(&self) -> &'static [&'static str] {
        &[
            "scheduled_event_reminders",
            "scheduled_events",
            "scheduling_links",
        ]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(section(tx, candidate))
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            erase(tx, candidate).await?;
            Ok(Vec::new())
        })
    }
}
