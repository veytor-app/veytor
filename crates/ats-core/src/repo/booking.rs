//! The reads and writes of the booking transaction (interview scheduling spec §7.6), all inside
//! the caller's guarded transaction.

use jiff::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{
    ApplicationId, BusinessUnitId, CalendarConnectionId, CandidateId, InterviewerPoolId, JobId,
    ScheduledEventId, SchedulingLinkId, UserId,
};
use crate::repo::{from_micros, micros, record_query, tenant_sql};
use crate::scheduling::Interval;
use crate::scheduling::availability::BookedInterview;
use crate::scheduling::booking::{
    ReminderChannel, ScheduledEventCancelReason, ScheduledEventStatus, SchedulingLinkStatus,
};
use crate::tenancy::TenantTx;

const LINK_CANDIDATE: &str = "\
SELECT candidate_id FROM scheduling_links
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const LOCK_LINK: &str = "\
SELECT job_id, application_id, candidate_id, pool_id, interviewer_user_id, duration_minutes,
       min_notice_minutes, horizon_days, status, link_version, reschedule_count,
       (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at
FROM scheduling_links
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR UPDATE";

const READ_LINK: &str = "\
SELECT job_id, application_id, candidate_id, pool_id, interviewer_user_id, duration_minutes,
       min_notice_minutes, horizon_days, status, link_version, reschedule_count,
       (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at
FROM scheduling_links
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const LOCK_CONNECTIONS: &str = "\
SELECT id, user_id, provider, provider_account_id, status, revision
FROM calendar_connections
WHERE /*tenant*/organization_id = $1 AND user_id = ANY($2)
ORDER BY user_id
FOR SHARE";

const CLOCK: &str = "SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint";

/// Across units: an interviewer is one person.
const CONFIRMED_EVENTS: &str = "\
SELECT (extract(epoch FROM starts_at) * 1000000)::bigint AS starts_at,
       (extract(epoch FROM ends_at) * 1000000)::bigint AS ends_at,
       (extract(epoch FROM lower(blocked_range)) * 1000000)::bigint AS blocked_from,
       (extract(epoch FROM upper(blocked_range)) * 1000000)::bigint AS blocked_to
FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND interviewer_user_id = $2 AND status = 'confirmed'
  AND starts_at >= to_timestamp($3::float8 / 1000000)
  AND starts_at < to_timestamp($4::float8 / 1000000)";

const INSERT_EVENT: &str = "\
INSERT INTO scheduled_events (
    id, organization_id, business_unit_id, job_id, application_id, link_id, candidate_id,
    interviewer_user_id, pool_id, connection_id, provider, provider_account_id, starts_at,
    ends_at, blocked_range, interviewer_time_zone, candidate_time_zone, status, calendar_sync,
    sync_operation, reminder_channel, confirmation_delivery, booked_at, reminder_destination
) VALUES (
    $3, $1, $2, $4, $5, $6, $7, $8, $9, $10, $11, $12,
    to_timestamp($13::float8 / 1000000), to_timestamp($14::float8 / 1000000),
    tstzrange(to_timestamp($13::float8 / 1000000), to_timestamp($15::float8 / 1000000)),
    $16, $17, 'confirmed', 'pending', 'create', $18, 'pending',
    to_timestamp($19::float8 / 1000000), $20
)";

const MARK_LINK_BOOKED: &str = "\
UPDATE scheduling_links
SET status = 'booked', updated_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const MOVE_CURSOR: &str = "\
UPDATE interviewer_pools SET round_robin_cursor = $4
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

/// The delete of a create that was never sent is done at once: the first generation of the
/// create, waiting or refused, with no attempt and no provider event.
const CANCEL_EVENT: &str = "\
UPDATE scheduled_events
SET status = 'cancelled', cancel_reason = $4,
    cancelled_at = to_timestamp($5::float8 / 1000000),
    sync_operation = 'delete',
    calendar_sync = CASE
        WHEN sync_operation = 'create' AND calendar_sync IN ('pending', 'failed')
            AND sync_attempts = 0
            AND sync_generation = 1 AND provider_event_id IS NULL THEN 'synced'
        ELSE 'pending'
    END,
    calendar_sync_reason = NULL, sync_generation = sync_generation + 1, sync_attempts = 0,
    sync_claim_token = NULL,
    confirmation_delivery = CASE
        WHEN confirmation_delivery = 'pending' THEN 'skipped' ELSE confirmation_delivery
    END
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND status = 'confirmed'";

/// Locked before they are skipped, in the order of ADR 0023 A4: after the event, by ascending ID.
const LOCK_REMINDERS: &str = "\
SELECT id FROM scheduled_event_reminders
WHERE /*tenant*/organization_id = $1 AND event_id = $2
ORDER BY id FOR UPDATE";

const SKIP_REMINDERS: &str = "\
UPDATE scheduled_event_reminders
SET status = 'skipped', outcome_code = 'event_cancelled', claim_token = NULL,
    claimed_until = NULL
WHERE /*tenant*/organization_id = $1 AND event_id = $2 AND status IN ('pending', 'sending')";

/// The link as the booking reads it under its lock.
pub(crate) struct LockedLink {
    pub job_id: JobId,
    pub application_id: ApplicationId,
    pub candidate_id: CandidateId,
    pub pool_id: Option<InterviewerPoolId>,
    pub interviewer_user_id: Option<UserId>,
    pub duration_minutes: u16,
    pub min_notice_minutes: i32,
    pub horizon_days: i16,
    pub status: SchedulingLinkStatus,
    pub link_version: i32,
    pub expires_at: Timestamp,
    pub reschedule_count: i16,
}

pub(crate) struct ConnectionRow {
    pub id: CalendarConnectionId,
    pub user_id: UserId,
    pub provider: String,
    pub provider_account_id: String,
    pub active: bool,
    pub revision: i64,
}

pub(crate) struct NewEvent<'a> {
    pub id: ScheduledEventId,
    pub link_id: SchedulingLinkId,
    pub link: &'a LockedLink,
    pub interviewer: UserId,
    pub connection_id: CalendarConnectionId,
    pub provider: &'a str,
    pub provider_account_id: &'a str,
    pub starts_at: Timestamp,
    pub ends_at: Timestamp,
    pub blocked_until: Timestamp,
    pub interviewer_time_zone: &'a str,
    pub candidate_time_zone: &'a str,
    pub reminder_channel: ReminderChannel,
    pub booked_at: Timestamp,
    /// The keyed digest that binds a messaging reminder to the chosen number.
    pub reminder_destination: Option<[u8; 32]>,
}

fn unreadable(what: &'static str) -> DbError {
    DbError::from(sqlx::Error::Decode(what.into()))
}

/// The candidate of the link, read without a lock so that the candidate is locked first.
pub(crate) async fn link_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
) -> Result<Option<CandidateId>, DbError> {
    let organization_id = tx.organization_id();
    let id: Option<Uuid> = sqlx::query_scalar(&tenant_sql(LINK_CANDIDATE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(link.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    Ok(id.map(CandidateId::from_uuid))
}

pub(crate) async fn lock_link(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
) -> Result<Option<LockedLink>, DbError> {
    link_row(LOCK_LINK, tx, unit, link).await
}

/// The link as [`lock_link`] reads it, without the lock.
pub(crate) async fn read_link(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
) -> Result<Option<LockedLink>, DbError> {
    link_row(READ_LINK, tx, unit, link).await
}

async fn link_row(
    statement: &'static str,
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
) -> Result<Option<LockedLink>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(statement))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(link.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        let status: String = row.try_get("status")?;
        let pool: Option<Uuid> = row.try_get("pool_id")?;
        let interviewer: Option<Uuid> = row.try_get("interviewer_user_id")?;
        let duration: i16 = row.try_get("duration_minutes")?;
        Ok(LockedLink {
            job_id: JobId::from_uuid(row.try_get("job_id")?),
            application_id: ApplicationId::from_uuid(row.try_get("application_id")?),
            candidate_id: CandidateId::from_uuid(row.try_get("candidate_id")?),
            pool_id: pool.map(InterviewerPoolId::from_uuid),
            interviewer_user_id: interviewer.map(UserId::from_uuid),
            duration_minutes: u16::try_from(duration).map_err(|_| unreadable("link duration"))?,
            min_notice_minutes: row.try_get("min_notice_minutes")?,
            horizon_days: row.try_get("horizon_days")?,
            status: SchedulingLinkStatus::parse(&status)
                .ok_or_else(|| unreadable("link status"))?,
            link_version: row.try_get("link_version")?,
            reschedule_count: row.try_get("reschedule_count")?,
            expires_at: from_micros(row.try_get("expires_at")?),
        })
    })
    .transpose()
}

/// The connections of `users`, shared until the transaction ends.
pub(crate) async fn lock_connections(
    tx: &mut TenantTx,
    users: &[UserId],
) -> Result<Vec<ConnectionRow>, DbError> {
    let organization_id = tx.organization_id();
    let ids: Vec<Uuid> = users.iter().map(|user| user.as_uuid()).collect();
    let rows = sqlx::query(&tenant_sql(LOCK_CONNECTIONS))
        .bind(organization_id.as_uuid())
        .bind(ids)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter()
        .map(|row| {
            let status: String = row.try_get("status")?;
            Ok(ConnectionRow {
                id: CalendarConnectionId::from_uuid(row.try_get("id")?),
                user_id: UserId::from_uuid(row.try_get("user_id")?),
                provider: row.try_get("provider")?,
                provider_account_id: row.try_get("provider_account_id")?,
                active: status == "active",
                revision: row.try_get("revision")?,
            })
        })
        .collect()
}

/// The database's clock now, not at the start of the transaction.
pub(crate) async fn clock(connection: &mut sqlx::PgConnection) -> Result<Timestamp, DbError> {
    Ok(from_micros(
        sqlx::query_scalar(CLOCK).fetch_one(connection).await?,
    ))
}

/// The interviewer's confirmed interviews that start in `[from, to)`.
pub(crate) async fn confirmed_events(
    tx: &mut TenantTx,
    interviewer: UserId,
    from: Timestamp,
    to: Timestamp,
) -> Result<Vec<BookedInterview>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(CONFIRMED_EVENTS))
        .bind(organization_id.as_uuid())
        .bind(interviewer.as_uuid())
        .bind(micros(from))
        .bind(micros(to))
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok(BookedInterview {
                start: from_micros(row.try_get("starts_at")?),
                end: from_micros(row.try_get("ends_at")?),
                blocked: Interval {
                    start: from_micros(row.try_get("blocked_from")?),
                    end: from_micros(row.try_get("blocked_to")?),
                },
            })
        })
        .collect()
}

/// `false` when an exclusion constraint of ADR 0023 A4 refuses the row. The transaction is then
/// aborted and can only roll back.
pub(crate) async fn insert_event(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    event: &NewEvent<'_>,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    record_query(INSERT_EVENT);
    let inserted = sqlx::query(INSERT_EVENT)
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(event.id.as_uuid())
        .bind(event.link.job_id.as_uuid())
        .bind(event.link.application_id.as_uuid())
        .bind(event.link_id.as_uuid())
        .bind(event.link.candidate_id.as_uuid())
        .bind(event.interviewer.as_uuid())
        .bind(event.link.pool_id.map(|pool| pool.as_uuid()))
        .bind(event.connection_id.as_uuid())
        .bind(event.provider)
        .bind(event.provider_account_id)
        .bind(micros(event.starts_at))
        .bind(micros(event.ends_at))
        .bind(micros(event.blocked_until))
        .bind(event.interviewer_time_zone)
        .bind(event.candidate_time_zone)
        .bind(event.reminder_channel.as_str())
        .bind(micros(event.booked_at))
        .bind(
            event
                .reminder_destination
                .as_ref()
                .map(|digest| &digest[..]),
        )
        .execute(tx.conn())
        .await;
    match inserted {
        Ok(_) => Ok(true),
        // exclusion_violation
        Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("23P01") => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn mark_link_booked(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
    at: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(MARK_LINK_BOOKED))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(link.as_uuid())
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The caller holds the pool's row lock.
pub(crate) async fn move_cursor(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    pool: InterviewerPoolId,
    member: UserId,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(MOVE_CURSOR))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(pool.as_uuid())
        .bind(member.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Cancels the event when it is `confirmed`. Returns whether it did.
pub(crate) async fn cancel_event(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    event: ScheduledEventId,
    reason: ScheduledEventCancelReason,
    at: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let updated = sqlx::query(&tenant_sql(CANCEL_EVENT))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(event.as_uuid())
        .bind(reason.as_str())
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    if updated.rows_affected() != 1 {
        return Ok(false);
    }
    for statement in [LOCK_REMINDERS, SKIP_REMINDERS] {
        sqlx::query(&tenant_sql(statement))
            .bind(organization_id.as_uuid())
            .bind(event.as_uuid())
            .execute(tx.conn())
            .await?;
    }
    Ok(true)
}

const EVENT_OF_LINK: &str = "\
SELECT id, status, cancel_reason,
    (extract(epoch FROM starts_at) * 1000000)::bigint AS starts_at,
    (extract(epoch FROM ends_at) * 1000000)::bigint AS ends_at
FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND link_id = $3
  AND (($4::uuid IS NULL AND status = 'confirmed') OR id = $4)";

const EVENT_OWNER: &str = "\
SELECT link_id, candidate_id, application_id FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const SET_NOTIFIED: &str = "\
UPDATE scheduled_events SET candidate_notified = $4
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const RESCHEDULE_LINK: &str = "\
UPDATE scheduling_links
SET status = 'open', reschedule_count = reschedule_count + 1,
    expires_at = greatest(expires_at, to_timestamp($5::float8 / 1000000)),
    updated_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const REOPEN_LINK: &str = "\
UPDATE scheduling_links
SET status = 'open', expires_at = greatest(expires_at, to_timestamp($5::float8 / 1000000)),
    updated_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const CANCEL_LINK: &str = "\
UPDATE scheduling_links
SET status = 'cancelled', cancel_reason = $4, updated_at = to_timestamp($5::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

pub(crate) struct EventRow {
    pub id: ScheduledEventId,
    pub status: ScheduledEventStatus,
    pub cancel_reason: Option<ScheduledEventCancelReason>,
    pub starts_at: Timestamp,
    pub ends_at: Timestamp,
}

async fn event_row(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
    event: Option<ScheduledEventId>,
) -> Result<Option<EventRow>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(EVENT_OF_LINK))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(link.as_uuid())
        .bind(event.map(ScheduledEventId::as_uuid))
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        let status: String = row.try_get("status")?;
        let reason: Option<String> = row.try_get("cancel_reason")?;
        Ok(EventRow {
            id: ScheduledEventId::from_uuid(row.try_get("id")?),
            status: ScheduledEventStatus::parse(&status)
                .ok_or_else(|| unreadable("event status"))?,
            cancel_reason: reason
                .map(|reason| {
                    ScheduledEventCancelReason::parse(&reason)
                        .ok_or_else(|| unreadable("cancel reason"))
                })
                .transpose()?,
            starts_at: from_micros(row.try_get("starts_at")?),
            ends_at: from_micros(row.try_get("ends_at")?),
        })
    })
    .transpose()
}

pub(crate) async fn confirmed_event_of_link(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
) -> Result<Option<EventRow>, DbError> {
    event_row(tx, unit, link, None).await
}

pub(crate) async fn event_of_link(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
    event: ScheduledEventId,
) -> Result<Option<EventRow>, DbError> {
    event_row(tx, unit, link, Some(event)).await
}

pub(crate) async fn event_owner(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    event: ScheduledEventId,
) -> Result<Option<(SchedulingLinkId, CandidateId, ApplicationId)>, DbError> {
    let organization_id = tx.organization_id();
    let row: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(&tenant_sql(EVENT_OWNER))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(event.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    Ok(row.map(|(link, candidate, application)| {
        (
            SchedulingLinkId::from_uuid(link),
            CandidateId::from_uuid(candidate),
            ApplicationId::from_uuid(application),
        )
    }))
}

pub(crate) async fn set_notified(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    event: ScheduledEventId,
    notified: bool,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(SET_NOTIFIED))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(event.as_uuid())
        .bind(notified)
        .execute(tx.conn())
        .await?;
    Ok(())
}

async fn open_link(
    statement: &'static str,
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
    at: Timestamp,
    until: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(statement))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(link.as_uuid())
        .bind(micros(at))
        .bind(micros(until))
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) async fn reschedule_link(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
    at: Timestamp,
    until: Timestamp,
) -> Result<(), DbError> {
    open_link(RESCHEDULE_LINK, tx, unit, link, at, until).await
}

pub(crate) async fn reopen_link(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
    at: Timestamp,
    until: Timestamp,
) -> Result<(), DbError> {
    open_link(REOPEN_LINK, tx, unit, link, at, until).await
}

pub(crate) async fn cancel_link(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    link: SchedulingLinkId,
    reason: &'static str,
    at: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(CANCEL_LINK))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(link.as_uuid())
        .bind(reason)
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(())
}
