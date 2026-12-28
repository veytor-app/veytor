//! The staff side of scheduling links (interview scheduling spec §7.4), and the end of links sent
//! to a contact key that changed (§7.5).
//!
//! Every write takes the candidate `FOR UPDATE` first, then the link (ADR 0023 A4). No function
//! here derives a token: a share answers the version, and the caller derives it after the commit.

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::{
    CalendarSync, CalendarSyncReason, ConfirmationChannel, ConfirmationDelivery, InvitationChannel,
    InvitationDelivery, ReminderChannel, ReminderOffset, ReminderOutcome, ReminderRecipient,
    ReminderStatus, ScheduledEventCancelReason, ScheduledEventStatus, SchedulingLinkStatus,
};
use std::collections::{BTreeMap, BTreeSet};

use super::change::{Queues, can_cancel, end_by_team};
use crate::country_packs::{FieldKind, NoticeLocale, Severity};
use crate::db::DbError;
use crate::ids::{
    ApplicationId, BusinessUnitId, CandidateId, InterviewerPoolId, JobId, ScheduledEventId,
    SchedulingLinkId, UserId,
};
use crate::jobs::JobLanguage;
use crate::jobs::guardrail::{Finding, JobGuardrail};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::queue::{SchedulingInvitationInput, SchedulingInvitationQueue};
use crate::repo::{self, from_micros, micros, tenant_sql};
use crate::scheduling::pools::{Eligibility, Interviewer, Writer};
use crate::tenancy::TenantTx;

pub const MAX_TITLE_CHARS: usize = 120;
const DEFAULT_MIN_NOTICE_MINUTES: u32 = 720;
const DEFAULT_HORIZON_DAYS: u16 = 14;
const DEFAULT_EXPIRES_IN_DAYS: u16 = 7;

/// What a create asks for, as received.
pub struct LinkInput {
    pub pool: Option<InterviewerPoolId>,
    pub interviewer: Option<UserId>,
    /// Staff free text: never logged.
    pub title: String,
    pub duration_minutes: u16,
    pub min_notice_minutes: Option<u32>,
    pub horizon_days: Option<u16>,
    pub expires_in_days: Option<u16>,
}

/// Who a link books with: exactly one of a pool and one interviewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkTarget {
    Pool(InterviewerPoolId),
    Interviewer(UserId),
}

/// A [`LinkInput`] that holds every rule of spec §5.5.
pub struct ValidLink {
    pub target: LinkTarget,
    pub title: String,
    pub duration_minutes: u16,
    pub min_notice_minutes: u32,
    pub horizon_days: u16,
    pub expires_in_days: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Violation {
    pub pointer: &'static str,
    pub code: &'static str,
    pub message: &'static str,
}

fn violation(pointer: &'static str, code: &'static str, message: &'static str) -> Violation {
    Violation {
        pointer,
        code,
        message,
    }
}

pub fn valid_expiry(days: u16) -> Result<u16, Violation> {
    if (1..=30).contains(&days) {
        Ok(days)
    } else {
        Err(violation(
            "/expires_in_days",
            "scheduling.expiry_invalid",
            "A link expires after 1 to 30 days.",
        ))
    }
}

/// Checks every rule at once, so the answer names each wrong field.
pub fn validate(input: LinkInput) -> Result<ValidLink, Vec<Violation>> {
    let mut violations = Vec::new();
    let target = match (input.pool, input.interviewer) {
        (Some(pool), None) => Some(LinkTarget::Pool(pool)),
        (None, Some(user)) => Some(LinkTarget::Interviewer(user)),
        _ => {
            violations.push(violation(
                "",
                "scheduling.target_invalid",
                "Name exactly one of a pool and an interviewer.",
            ));
            None
        }
    };
    let title = input.title.trim().to_owned();
    if !(1..=MAX_TITLE_CHARS).contains(&title.chars().count()) || title.contains(char::is_control) {
        violations.push(violation(
            "/title",
            "scheduling.title_invalid",
            "The title has 1 to 120 characters on one line.",
        ));
    }
    let duration = input.duration_minutes;
    if !(15..=240).contains(&duration) || !duration.is_multiple_of(15) {
        violations.push(violation(
            "/duration_minutes",
            "scheduling.duration_invalid",
            "An interview lasts 15 to 240 minutes, in quarter hours.",
        ));
    }
    let min_notice_minutes = input
        .min_notice_minutes
        .unwrap_or(DEFAULT_MIN_NOTICE_MINUTES);
    if min_notice_minutes > 10_080 {
        violations.push(violation(
            "/min_notice_minutes",
            "scheduling.notice_invalid",
            "The notice is at most 7 days.",
        ));
    }
    let horizon_days = input.horizon_days.unwrap_or(DEFAULT_HORIZON_DAYS);
    if !(1..=60).contains(&horizon_days) {
        violations.push(violation(
            "/horizon_days",
            "scheduling.horizon_invalid",
            "The horizon is 1 to 60 days.",
        ));
    }
    let expires_in_days =
        match valid_expiry(input.expires_in_days.unwrap_or(DEFAULT_EXPIRES_IN_DAYS)) {
            Ok(days) => days,
            Err(wrong) => {
                violations.push(wrong);
                DEFAULT_EXPIRES_IN_DAYS
            }
        };
    match target {
        Some(target) if violations.is_empty() => Ok(ValidLink {
            target,
            title,
            duration_minutes: duration,
            min_notice_minutes,
            horizon_days,
            expires_in_days,
        }),
        _ => Err(violations),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("not found")]
    NotFound,
    #[error("the application is held")]
    ApplicationHeld,
    #[error("the candidate was erased")]
    Anonymized,
    /// No eligible interviewer: every one the link names, with the reason.
    #[error("no interviewer can be booked")]
    NotConnected(Vec<Interviewer>),
    #[error("the application already has a link for its stage")]
    Exists(SchedulingLinkId),
    #[error("the pool is archived")]
    PoolArchived,
    #[error("the interviewer may not interview in this unit")]
    NoAccess,
    /// The guardrail refused the title.
    #[error("the title breaks a rule")]
    Title(Vec<Finding>),
    /// The link's status does not allow the operation.
    #[error("the link is over")]
    Closed,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<sqlx::Error> for LinkError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error.into())
    }
}

/// A link as a response shows it. No `Debug`: the title is staff free text.
pub struct LinkRecord {
    pub id: SchedulingLinkId,
    pub application_id: ApplicationId,
    pub candidate_id: CandidateId,
    pub stage_id: Uuid,
    pub pool: Option<(Uuid, String)>,
    pub interviewer: Option<(Uuid, String)>,
    pub title: Option<String>,
    pub duration_minutes: i16,
    pub min_notice_minutes: i32,
    pub horizon_days: i16,
    pub status: SchedulingLinkStatus,
    pub expires_at: Timestamp,
    pub link_version: i32,
    pub reschedule_count: i16,
    pub invitation_channel: InvitationChannel,
    pub invitation_delivery: InvitationDelivery,
    pub shared_at: Option<Timestamp>,
    pub created_by: Value,
    pub created_at: Timestamp,
}

pub struct EventReminder {
    pub recipient: ReminderRecipient,
    pub offset_kind: ReminderOffset,
    pub channel: ReminderChannel,
    pub status: ReminderStatus,
    pub outcome_code: Option<ReminderOutcome>,
}

/// An interview as staff see it. No `Debug`: it holds names and free text.
pub struct EventRecord {
    pub id: ScheduledEventId,
    pub link_id: SchedulingLinkId,
    pub application_id: ApplicationId,
    pub candidate_id: CandidateId,
    /// Personal data: the caller masks it.
    pub candidate_name: Option<String>,
    pub job_id: JobId,
    pub job_title: String,
    pub title: Option<String>,
    pub starts_at: Timestamp,
    pub ends_at: Timestamp,
    pub interviewer: (Uuid, String),
    /// Confirmed, not started, and the interviewer can no longer interview in the unit.
    pub interviewer_unavailable: bool,
    pub pool: Option<(Uuid, String)>,
    pub status: ScheduledEventStatus,
    pub cancel_reason: Option<ScheduledEventCancelReason>,
    pub calendar_sync: CalendarSync,
    pub calendar_sync_reason: Option<CalendarSyncReason>,
    pub video_url: Option<String>,
    pub candidate_time_zone: Option<String>,
    pub reminder_channel: ReminderChannel,
    pub confirmation_channel: Option<ConfirmationChannel>,
    pub confirmation_delivery: ConfirmationDelivery,
    pub candidate_notified: bool,
    pub reminders: Vec<EventReminder>,
    pub booked_at: Timestamp,
    pub cancelled_at: Option<Timestamp>,
}

macro_rules! select_links {
    ($filter:literal) => {
        concat!(
            "SELECT l.id, l.application_id, l.candidate_id, l.stage_id, l.pool_id, p.name AS pool_name,
    l.interviewer_user_id, u.display_name AS interviewer_name, l.title, l.duration_minutes,
    l.min_notice_minutes, l.horizon_days, l.status,
    (extract(epoch FROM l.expires_at) * 1000000)::bigint AS expires_at, l.link_version,
    l.reschedule_count, l.invitation_channel, l.invitation_delivery,
    (extract(epoch FROM l.shared_at) * 1000000)::bigint AS shared_at, l.created_by,
    (extract(epoch FROM l.created_at) * 1000000)::bigint AS created_at
FROM scheduling_links l
LEFT JOIN interviewer_pools p ON p.organization_id = l.organization_id AND p.id = l.pool_id
LEFT JOIN users u ON u.organization_id = l.organization_id AND u.id = l.interviewer_user_id
WHERE /*tenant*/l.organization_id = $1 AND l.business_unit_id = $2 AND ",
            $filter
        )
    };
}

const GET: &str = select_links!("l.id = $3");
const OF_APPLICATION: &str =
    select_links!("l.application_id = $3 ORDER BY l.created_at DESC, l.id DESC");

const APPLICATION: &str = "\
SELECT candidate_id FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const LOCK_APPLICATION: &str = "\
SELECT job_id, current_stage_id, automations_held FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR SHARE";

const CANDIDATE_OF_LINK: &str = "\
SELECT candidate_id, application_id FROM scheduling_links
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

/// Ends the links of one application whose lifetime is over, as the sweep would, so a write never
/// acts on one the sweep has not reached.
const SETTLE: &str = "\
UPDATE scheduling_links l
SET status = CASE l.status WHEN 'open' THEN 'expired' ELSE 'completed' END, updated_at = now()
WHERE /*tenant*/l.organization_id = $1 AND l.business_unit_id = $2 AND l.application_id = $3
  AND ((l.status = 'open' AND l.expires_at <= now())
       OR (l.status = 'booked' AND EXISTS (
               SELECT 1 FROM scheduled_events e
               WHERE e.organization_id = l.organization_id AND e.link_id = l.id
                 AND e.status = 'confirmed' AND e.ends_at + INTERVAL '24 hours' < now())))";

const LOCK_LINK: &str = "\
SELECT status FROM scheduling_links
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR UPDATE";

const LIVE_LINK: &str = "\
SELECT id FROM scheduling_links
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
  AND stage_id = $4 AND status IN ('open', 'booked')";

const INSERT: &str = "\
INSERT INTO scheduling_links
    (id, organization_id, business_unit_id, job_id, application_id, candidate_id, stage_id,
     pool_id, interviewer_user_id, title, duration_minutes, min_notice_minutes, horizon_days,
     status, expires_at, invitation_channel, invitation_delivery, created_by, created_at,
     updated_at)
VALUES ($3, $1, $2, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, 'open',
    timestamptz 'epoch' + $14 * interval '1 microsecond', $15, $16, $17,
    timestamptz 'epoch' + $18 * interval '1 microsecond',
    timestamptz 'epoch' + $18 * interval '1 microsecond')";

/// A resend: a new version and a new delivery. The claim of the old one is gone, so its result
/// write changes nothing. Only an `open` link's expiry moves,
/// and only later.
const RESEND: &str = "\
UPDATE scheduling_links
SET link_version = link_version + 1,
    expires_at = CASE WHEN status = 'open' AND $4::bigint IS NOT NULL
                      THEN greatest(expires_at,
                                    timestamptz 'epoch' + $4 * interval '1 microsecond')
                      ELSE expires_at END,
    invitation_channel = $5, invitation_delivery = $6, claimed_until = NULL, claim_token = NULL,
    attempts = 0, updated_at = timestamptz 'epoch' + $7 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const SHARE: &str = "\
UPDATE scheduling_links
SET link_version = link_version + 1,
    expires_at = CASE WHEN status = 'open' THEN greatest(expires_at,
                      timestamptz 'epoch' + $4 * interval '1 microsecond')
                      ELSE expires_at END,
    invitation_channel = 'shared', invitation_delivery = 'shared', sent_to_digest = NULL,
    claimed_until = NULL, claim_token = NULL,
    shared_at = timestamptz 'epoch' + $5 * interval '1 microsecond',
    updated_at = timestamptz 'epoch' + $5 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const CANCEL: &str = "\
UPDATE scheduling_links
SET status = 'cancelled', cancel_reason = 'staff',
    updated_at = timestamptz 'epoch' + $4 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

/// Every link sent to a changed key: a new version, no digest, and no delivery under way.
const END_LINKS_OF_KEYS: &str = "\
UPDATE scheduling_links
SET link_version = link_version + 1,
    invitation_delivery = CASE WHEN invitation_delivery IN ('pending', 'sending')
                               THEN 'recipient_changed' ELSE invitation_delivery END,
    claimed_until = NULL, claim_token = NULL, sent_to_digest = NULL,
    updated_at = timestamptz 'epoch' + $5 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND invitation_channel = ANY($4) AND status IN ('open', 'booked')";

macro_rules! select_events {
    ($filter:literal) => {
        concat!(
            "SELECT e.business_unit_id, e.id, e.link_id, e.application_id, e.candidate_id, c.full_name AS candidate_name,
    e.job_id, j.title AS job_title, l.title,
    (extract(epoch FROM e.starts_at) * 1000000)::bigint AS starts_at,
    (extract(epoch FROM e.ends_at) * 1000000)::bigint AS ends_at,
    e.interviewer_user_id, u.display_name AS interviewer_name, e.pool_id, p.name AS pool_name,
    e.status, e.cancel_reason, e.calendar_sync, e.calendar_sync_reason, e.video_url,
    e.candidate_time_zone, e.reminder_channel, e.confirmation_channel, e.confirmation_delivery,
    e.candidate_notified,
    (extract(epoch FROM e.booked_at) * 1000000)::bigint AS booked_at,
    (extract(epoch FROM e.cancelled_at) * 1000000)::bigint AS cancelled_at,
    e.status = 'confirmed' AND e.starts_at > now() AS upcoming
FROM scheduled_events e
JOIN scheduling_links l ON l.organization_id = e.organization_id AND l.id = e.link_id
JOIN candidates c ON c.organization_id = e.organization_id AND c.id = e.candidate_id
JOIN jobs j ON j.organization_id = e.organization_id AND j.id = e.job_id
JOIN users u ON u.organization_id = e.organization_id AND u.id = e.interviewer_user_id
LEFT JOIN interviewer_pools p ON p.organization_id = e.organization_id AND p.id = e.pool_id
WHERE /*tenant*/e.organization_id = $1 AND ",
            $filter
        )
    };
}

const EVENTS_OF_APPLICATION: &str = select_events!(
    "e.business_unit_id = $2 AND e.application_id = $3
ORDER BY e.starts_at DESC, e.id DESC"
);

/// One user's confirmed interviews in every unit, soonest first.
const EVENTS_OF_INTERVIEWER: &str = select_events!(
    "e.interviewer_user_id = $2 AND e.status = 'confirmed'
  AND ($3::bigint IS NULL OR e.starts_at >= to_timestamp($3::float8 / 1000000))
  AND ($4::bigint IS NULL OR e.starts_at < to_timestamp($4::float8 / 1000000))
ORDER BY e.starts_at, e.id"
);

/// One user's interviews still to come in every unit, soonest first, with their total.
const COMING: &str = "\
SELECT e.id, e.business_unit_id, b.name AS business_unit_name, e.application_id,
    j.title AS job_title, (extract(epoch FROM e.starts_at) * 1000000)::bigint AS starts_at,
    count(*) OVER () AS total
FROM scheduled_events e
JOIN jobs j ON j.organization_id = e.organization_id AND j.id = e.job_id
JOIN business_units b ON b.organization_id = e.organization_id AND b.id = e.business_unit_id
WHERE /*tenant*/e.organization_id = $1 AND e.interviewer_user_id = $2
  AND e.status = 'confirmed' AND e.starts_at > now()
ORDER BY e.starts_at, e.id
LIMIT $3";

/// The most interviews [`coming`] lists.
pub const COMING_LIMIT: i64 = 50;

/// A coming interview, without any data of its candidate.
pub struct ComingInterview {
    pub id: ScheduledEventId,
    pub business_unit: (Uuid, String),
    pub application_id: ApplicationId,
    pub job_title: String,
    pub starts_at: Timestamp,
}

/// The user's confirmed interviews that have not started, in every unit of the organization:
/// at most [`COMING_LIMIT`], soonest first, and how many there are in all.
pub async fn coming(
    tx: &mut TenantTx,
    user: UserId,
) -> Result<(Vec<ComingInterview>, i64), DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(COMING))
        .bind(organization_id.as_uuid())
        .bind(user.as_uuid())
        .bind(COMING_LIMIT)
        .fetch_all(tx.conn())
        .await?;
    let total = match rows.first() {
        Some(row) => row.try_get("total")?,
        None => 0,
    };
    let items = rows
        .iter()
        .map(|row| {
            Ok(ComingInterview {
                id: ScheduledEventId::from_uuid(row.try_get("id")?),
                business_unit: (
                    row.try_get("business_unit_id")?,
                    row.try_get("business_unit_name")?,
                ),
                application_id: ApplicationId::from_uuid(row.try_get("application_id")?),
                job_title: row.try_get("job_title")?,
                starts_at: time(row, "starts_at")?,
            })
        })
        .collect::<Result<_, DbError>>()?;
    Ok((items, total))
}

const EVENT: &str = select_events!("e.business_unit_id = $2 AND e.id = $3");

const REMINDERS: &str = "\
SELECT event_id, recipient, offset_kind, channel, status, outcome_code
FROM scheduled_event_reminders
WHERE /*tenant*/organization_id = $1 AND event_id = ANY($2)
ORDER BY due_at, id";

fn stored<T>(row: &PgRow, column: &str, parse: fn(&str) -> Option<T>) -> Result<T, DbError> {
    let text: String = row.try_get(column)?;
    parse(&text).ok_or_else(|| DbError::Query(format!("unknown value in {column}").into()))
}

fn optional<T>(
    row: &PgRow,
    column: &str,
    parse: fn(&str) -> Option<T>,
) -> Result<Option<T>, DbError> {
    let text: Option<String> = row.try_get(column)?;
    text.map(|text| {
        parse(&text).ok_or_else(|| DbError::Query(format!("unknown value in {column}").into()))
    })
    .transpose()
}

fn named(row: &PgRow, id: &str, name: &str) -> Result<Option<(Uuid, String)>, DbError> {
    let id: Option<Uuid> = row.try_get(id)?;
    let name: Option<String> = row.try_get(name)?;
    Ok(id.zip(name))
}

fn time(row: &PgRow, column: &str) -> Result<Timestamp, DbError> {
    Ok(from_micros(row.try_get(column)?))
}

fn optional_time(row: &PgRow, column: &str) -> Result<Option<Timestamp>, DbError> {
    Ok(row.try_get::<Option<i64>, _>(column)?.map(from_micros))
}

fn link_record(row: &PgRow) -> Result<LinkRecord, DbError> {
    Ok(LinkRecord {
        id: SchedulingLinkId::from_uuid(row.try_get("id")?),
        application_id: ApplicationId::from_uuid(row.try_get("application_id")?),
        candidate_id: CandidateId::from_uuid(row.try_get("candidate_id")?),
        stage_id: row.try_get("stage_id")?,
        pool: named(row, "pool_id", "pool_name")?,
        interviewer: named(row, "interviewer_user_id", "interviewer_name")?,
        title: row.try_get("title")?,
        duration_minutes: row.try_get("duration_minutes")?,
        min_notice_minutes: row.try_get("min_notice_minutes")?,
        horizon_days: row.try_get("horizon_days")?,
        status: stored(row, "status", SchedulingLinkStatus::parse)?,
        expires_at: time(row, "expires_at")?,
        link_version: row.try_get("link_version")?,
        reschedule_count: row.try_get("reschedule_count")?,
        invitation_channel: stored(row, "invitation_channel", InvitationChannel::parse)?,
        invitation_delivery: stored(row, "invitation_delivery", InvitationDelivery::parse)?,
        shared_at: optional_time(row, "shared_at")?,
        created_by: row.try_get("created_by")?,
        created_at: time(row, "created_at")?,
    })
}

pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: SchedulingLinkId,
) -> Result<LinkRecord, LinkError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(GET))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .ok_or(LinkError::NotFound)?;
    Ok(link_record(&row)?)
}

async fn candidate_of_application(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
) -> Result<CandidateId, LinkError> {
    let organization_id = tx.organization_id();
    let candidate: Option<Uuid> = sqlx::query_scalar(&tenant_sql(APPLICATION))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    candidate
        .map(CandidateId::from_uuid)
        .ok_or(LinkError::NotFound)
}

/// The application's links, newest first.
pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
) -> Result<Vec<LinkRecord>, LinkError> {
    candidate_of_application(tx, unit, application).await?;
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(OF_APPLICATION))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| link_record(row).map_err(LinkError::from))
        .collect()
}

/// The application's interviews, newest first.
pub async fn events(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
) -> Result<Vec<EventRecord>, LinkError> {
    candidate_of_application(tx, unit, application).await?;
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(EVENTS_OF_APPLICATION))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    let mut events = rows
        .iter()
        .map(event_record)
        .collect::<Result<Vec<_>, _>>()?;
    keep_unavailable(tx, unit, &mut events).await?;
    add_reminders(tx, &mut events).await?;
    Ok(events)
}

/// One interview of the unit.
pub async fn event(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ScheduledEventId,
) -> Result<EventRecord, LinkError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(EVENT))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .ok_or(LinkError::NotFound)?;
    let mut events = [event_record(&row)?];
    keep_unavailable(tx, unit, &mut events).await?;
    add_reminders(tx, &mut events).await?;
    let [event] = events;
    Ok(event)
}

/// The user's own confirmed interviews that start in `[from, to)`, soonest first, each only of
/// a unit where the user can interview now: an interview outlives the access it was booked with.
pub async fn of_interviewer(
    tx: &mut TenantTx,
    user: UserId,
    from: Option<Timestamp>,
    to: Option<Timestamp>,
) -> Result<Vec<(BusinessUnitId, EventRecord)>, LinkError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(EVENTS_OF_INTERVIEWER))
        .bind(organization_id.as_uuid())
        .bind(user.as_uuid())
        .bind(from.map(micros))
        .bind(to.map(micros))
        .fetch_all(tx.conn())
        .await?;
    let mut access: BTreeMap<Uuid, bool> = BTreeMap::new();
    let mut units = Vec::new();
    let mut events = Vec::new();
    for row in &rows {
        let unit: Uuid = row.try_get("business_unit_id")?;
        let allowed = match access.get(&unit) {
            Some(allowed) => *allowed,
            None => {
                let id = BusinessUnitId::from_uuid(unit);
                let allowed = repo::scheduling::interviewers(tx, id, &[user])
                    .await?
                    .iter()
                    .any(|interviewer| interviewer.has_access);
                access.insert(unit, allowed);
                allowed
            }
        };
        if allowed {
            units.push(BusinessUnitId::from_uuid(unit));
            let mut event = event_record(row)?;
            event.interviewer_unavailable = false;
            events.push(event);
        }
    }
    add_reminders(tx, &mut events).await?;
    Ok(units.into_iter().zip(events).collect())
}

/// [`event_record`] marks every upcoming interview of `unit`; this keeps the mark only where the
/// interviewer has lost their access, by the rule the booking uses.
async fn keep_unavailable(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    events: &mut [EventRecord],
) -> Result<(), DbError> {
    let users: Vec<UserId> = events
        .iter()
        .filter(|event| event.interviewer_unavailable)
        .map(|event| UserId::from_uuid(event.interviewer.0))
        .collect();
    if users.is_empty() {
        return Ok(());
    }
    let able: BTreeSet<Uuid> = repo::scheduling::interviewers(tx, unit, &users)
        .await?
        .into_iter()
        .filter(|interviewer| interviewer.has_access)
        .map(|interviewer| interviewer.user_id.as_uuid())
        .collect();
    for event in events {
        event.interviewer_unavailable &= !able.contains(&event.interviewer.0);
    }
    Ok(())
}

async fn add_reminders(tx: &mut TenantTx, events: &mut [EventRecord]) -> Result<(), LinkError> {
    let organization_id = tx.organization_id();
    let ids: Vec<Uuid> = events.iter().map(|event| event.id.as_uuid()).collect();
    let reminders = sqlx::query(&tenant_sql(REMINDERS))
        .bind(organization_id.as_uuid())
        .bind(ids)
        .fetch_all(tx.conn())
        .await?;
    for row in &reminders {
        let event_id: Uuid = row.try_get("event_id")?;
        let reminder = EventReminder {
            recipient: stored(row, "recipient", ReminderRecipient::parse)?,
            offset_kind: stored(row, "offset_kind", ReminderOffset::parse)?,
            channel: stored(row, "channel", ReminderChannel::parse)?,
            status: stored(row, "status", ReminderStatus::parse)?,
            outcome_code: optional(row, "outcome_code", ReminderOutcome::parse)?,
        };
        if let Some(event) = events.iter_mut().find(|e| e.id.as_uuid() == event_id) {
            event.reminders.push(reminder);
        }
    }
    Ok(())
}

fn event_record(row: &PgRow) -> Result<EventRecord, DbError> {
    Ok(EventRecord {
        id: ScheduledEventId::from_uuid(row.try_get("id")?),
        link_id: SchedulingLinkId::from_uuid(row.try_get("link_id")?),
        application_id: ApplicationId::from_uuid(row.try_get("application_id")?),
        candidate_id: CandidateId::from_uuid(row.try_get("candidate_id")?),
        candidate_name: row.try_get("candidate_name")?,
        job_id: JobId::from_uuid(row.try_get("job_id")?),
        job_title: row.try_get("job_title")?,
        title: row.try_get("title")?,
        starts_at: time(row, "starts_at")?,
        ends_at: time(row, "ends_at")?,
        interviewer: (
            row.try_get("interviewer_user_id")?,
            row.try_get("interviewer_name")?,
        ),
        interviewer_unavailable: row.try_get("upcoming")?,
        pool: named(row, "pool_id", "pool_name")?,
        status: stored(row, "status", ScheduledEventStatus::parse)?,
        cancel_reason: optional(row, "cancel_reason", ScheduledEventCancelReason::parse)?,
        calendar_sync: stored(row, "calendar_sync", CalendarSync::parse)?,
        calendar_sync_reason: optional(row, "calendar_sync_reason", CalendarSyncReason::parse)?,
        video_url: row.try_get("video_url")?,
        candidate_time_zone: row.try_get("candidate_time_zone")?,
        reminder_channel: stored(row, "reminder_channel", ReminderChannel::parse)?,
        confirmation_channel: optional(row, "confirmation_channel", ConfirmationChannel::parse)?,
        confirmation_delivery: stored(row, "confirmation_delivery", ConfirmationDelivery::parse)?,
        candidate_notified: row.try_get("candidate_notified")?,
        reminders: Vec::new(),
        booked_at: time(row, "booked_at")?,
        cancelled_at: optional_time(row, "cancelled_at")?,
    })
}

/// The delivery rule before the messaging channels of S4 (spec §7.4): email, or no channel.
fn delivery_rule(email: Option<&str>) -> (InvitationChannel, InvitationDelivery) {
    match email {
        Some(_) => (InvitationChannel::Email, InvitationDelivery::Pending),
        None => (InvitationChannel::None, InvitationDelivery::NoChannel),
    }
}

fn after_days(now: Timestamp, days: u16) -> Timestamp {
    now.checked_add(SignedDuration::from_hours(24 * i64::from(days)))
        .unwrap_or(Timestamp::MAX)
}

async fn record(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    writer: &Writer,
    candidate: CandidateId,
    event: AuditEvent,
) -> Result<(), DbError> {
    let entry = NewAuditEntry {
        business_unit_id: Some(unit),
        actor: writer.actor,
        subject: Subject::Candidate(candidate),
        event,
        trace_id: writer.trace_id.clone(),
        occurred_at: writer.now,
    };
    repo::audit_logs::append(tx, &entry).await?;
    Ok(())
}

async fn record_activity(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: &repo::candidates::Candidate,
    at: Timestamp,
) -> Result<(), DbError> {
    crate::pipeline::applications::record_activity(tx, unit, candidate, at)
        .await
        .map_err(|error| DbError::Query(Box::new(error)))
}

/// The interviewers a new link names, when at least one can be booked now (P2).
async fn check_target(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    target: LinkTarget,
) -> Result<(), LinkError> {
    let users = match target {
        LinkTarget::Pool(pool) => {
            let record = repo::scheduling::get_pool(tx, unit, pool)
                .await?
                .ok_or(LinkError::NotFound)?;
            if record.archived_at.is_some() {
                return Err(LinkError::PoolArchived);
            }
            repo::scheduling::pool_members(tx, unit, &[pool])
                .await?
                .into_iter()
                .map(|(_, user)| user)
                .collect()
        }
        LinkTarget::Interviewer(user) => vec![user],
    };
    let interviewers = repo::scheduling::interviewers(tx, unit, &users).await?;
    if let LinkTarget::Interviewer(_) = target {
        let named = interviewers.first().ok_or(LinkError::NotFound)?;
        if !named.has_access {
            return Err(LinkError::NoAccess);
        }
    }
    if !interviewers
        .iter()
        .any(|interviewer| interviewer.eligibility() == Eligibility::Eligible)
    {
        return Err(LinkError::NotConnected(interviewers));
    }
    Ok(())
}

/// Creates the link and queues its invitation, in the caller's transaction. Returns the link and
/// the guardrail's warnings on its title.
pub async fn create(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
    new: ValidLink,
    writer: &Writer,
    queue: &dyn SchedulingInvitationQueue,
) -> Result<(LinkRecord, Vec<Finding>), LinkError> {
    let organization_id = tx.organization_id();
    let candidate_id = candidate_of_application(tx, unit, application).await?;
    let candidate = repo::candidates::get_for_update(tx, unit, candidate_id)
        .await?
        .ok_or(LinkError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(LinkError::Anonymized);
    }
    let row = sqlx::query(&tenant_sql(LOCK_APPLICATION))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .ok_or(LinkError::NotFound)?;
    if row.try_get::<bool, _>("automations_held")? {
        return Err(LinkError::ApplicationHeld);
    }
    let job_id = JobId::from_uuid(row.try_get("job_id")?);
    let stage: Uuid = row.try_get("current_stage_id")?;
    settle(tx, unit, application).await?;
    let existing: Option<Uuid> = sqlx::query_scalar(&tenant_sql(LIVE_LINK))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .bind(stage)
        .fetch_optional(tx.conn())
        .await?;
    if let Some(existing) = existing {
        return Err(LinkError::Exists(SchedulingLinkId::from_uuid(existing)));
    }
    let job = repo::jobs::get(tx, unit, job_id)
        .await?
        .ok_or(LinkError::NotFound)?;
    let language = match candidate.locale {
        NoticeLocale::EnUs => JobLanguage::EnUs,
        NoticeLocale::PtBr => JobLanguage::PtBr,
    };
    let findings = JobGuardrail::check_text(
        &new.title,
        job.content.location.country,
        FieldKind::Text,
        language,
    );
    let (blocking, warnings): (Vec<_>, Vec<_>) = findings
        .into_iter()
        .partition(|finding| finding.severity == Severity::Block);
    if !blocking.is_empty() {
        return Err(LinkError::Title(blocking));
    }
    check_target(tx, unit, new.target).await?;

    let id = SchedulingLinkId::new();
    let (channel, delivery) = delivery_rule(candidate.email.as_deref());
    let (pool, interviewer) = match new.target {
        LinkTarget::Pool(pool) => (Some(pool.as_uuid()), None),
        LinkTarget::Interviewer(user) => (None, Some(user.as_uuid())),
    };
    let created_by = match writer.actor {
        Actor::ApiKey(key) => json!({ "kind": "api_key", "id": key.as_uuid() }),
        Actor::User(user) | Actor::UserViaMcp { user, .. } => {
            json!({ "kind": "user", "id": user.as_uuid() })
        }
        Actor::Candidate(_) | Actor::System => json!({ "kind": "system" }),
    };
    repo::record_query(INSERT);
    sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(job_id.as_uuid())
        .bind(application.as_uuid())
        .bind(candidate_id.as_uuid())
        .bind(stage)
        .bind(pool)
        .bind(interviewer)
        .bind(&new.title)
        .bind(i16::try_from(new.duration_minutes).unwrap_or(i16::MAX))
        .bind(i32::try_from(new.min_notice_minutes).unwrap_or(i32::MAX))
        .bind(i16::try_from(new.horizon_days).unwrap_or(i16::MAX))
        .bind(micros(after_days(writer.now, new.expires_in_days)))
        .bind(channel.as_str())
        .bind(delivery.as_str())
        .bind(created_by)
        .bind(micros(writer.now))
        .execute(tx.conn())
        .await?;
    record_activity(tx, unit, &candidate, writer.now).await?;
    let event = AuditEvent::SchedulingLinkCreated {
        link_id: id,
        application_id: application,
    };
    record(tx, unit, writer, candidate_id, event).await?;
    enqueue(tx, id, delivery, queue).await?;
    Ok((get(tx, unit, id).await?, warnings))
}

async fn enqueue(
    tx: &mut TenantTx,
    link: SchedulingLinkId,
    delivery: InvitationDelivery,
    queue: &dyn SchedulingInvitationQueue,
) -> Result<(), DbError> {
    if delivery == InvitationDelivery::Pending {
        let input = SchedulingInvitationInput {
            organization_id: tx.organization_id().as_uuid(),
            link_id: link.as_uuid(),
        };
        queue.enqueue(tx.conn(), &input).await?;
    }
    Ok(())
}

async fn settle(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(SETTLE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The candidate and the link of a write, both locked, with the link's status settled.
async fn lock(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: SchedulingLinkId,
) -> Result<(repo::candidates::Candidate, SchedulingLinkStatus), LinkError> {
    let organization_id = tx.organization_id();
    let (candidate, application): (Uuid, Uuid) = sqlx::query_as(&tenant_sql(CANDIDATE_OF_LINK))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .ok_or(LinkError::NotFound)?;
    let candidate = repo::candidates::get_for_update(tx, unit, CandidateId::from_uuid(candidate))
        .await?
        .ok_or(LinkError::NotFound)?;
    settle(tx, unit, ApplicationId::from_uuid(application)).await?;
    let status: String = sqlx::query_scalar(&tenant_sql(LOCK_LINK))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    let status = SchedulingLinkStatus::parse(&status)
        .ok_or_else(|| DbError::Query("unknown link status".into()))?;
    Ok((candidate, status))
}

fn is_live(status: SchedulingLinkStatus) -> bool {
    matches!(
        status,
        SchedulingLinkStatus::Open | SchedulingLinkStatus::Booked
    )
}

pub async fn resend(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: SchedulingLinkId,
    expires_in_days: Option<u16>,
    writer: &Writer,
    queue: &dyn SchedulingInvitationQueue,
) -> Result<LinkRecord, LinkError> {
    let (candidate, status) = lock(tx, unit, id).await?;
    if candidate.is_anonymized() {
        return Err(LinkError::Anonymized);
    }
    if !is_live(status) {
        return Err(LinkError::Closed);
    }
    let organization_id = tx.organization_id();
    let (channel, delivery) = delivery_rule(candidate.email.as_deref());
    sqlx::query(&tenant_sql(RESEND))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(expires_in_days.map(|days| micros(after_days(writer.now, days))))
        .bind(channel.as_str())
        .bind(delivery.as_str())
        .bind(micros(writer.now))
        .execute(tx.conn())
        .await?;
    record_activity(tx, unit, &candidate, writer.now).await?;
    let link = get(tx, unit, id).await?;
    let event = AuditEvent::SchedulingLinkResent {
        link_id: id,
        link_version: link.link_version,
    };
    record(tx, unit, writer, candidate.id, event).await?;
    enqueue(tx, id, delivery, queue).await?;
    Ok(link)
}

/// Ends every older link and makes the next version the one a staff user hands over. The caller
/// derives the token of the returned version after its commit.
pub async fn share(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: SchedulingLinkId,
    writer: &Writer,
) -> Result<LinkRecord, LinkError> {
    let (candidate, status) = lock(tx, unit, id).await?;
    if candidate.is_anonymized() {
        return Err(LinkError::Anonymized);
    }
    if !is_live(status) {
        return Err(LinkError::Closed);
    }
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(SHARE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(after_days(writer.now, DEFAULT_EXPIRES_IN_DAYS)))
        .bind(micros(writer.now))
        .execute(tx.conn())
        .await?;
    record_activity(tx, unit, &candidate, writer.now).await?;
    let link = get(tx, unit, id).await?;
    let event = AuditEvent::SchedulingLinkShared {
        link_id: id,
        link_version: link.link_version,
    };
    record(tx, unit, writer, candidate.id, event).await?;
    Ok(link)
}

/// Ends an `open` or `booked` link and cancels its interview, which must not have started.
pub async fn cancel(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: SchedulingLinkId,
    writer: &Writer,
    queues: Queues<'_>,
) -> Result<LinkRecord, LinkError> {
    let (candidate, status) = lock(tx, unit, id).await?;
    if !is_live(status) {
        return Err(LinkError::Closed);
    }
    if let Some(event) = repo::booking::confirmed_event_of_link(tx, unit, id).await? {
        if !can_cancel(&event, writer.now) {
            return Err(LinkError::Closed);
        }
        end_by_team(tx, queues, unit, &candidate, event.id, writer).await?;
    }
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(CANCEL))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(writer.now))
        .execute(tx.conn())
        .await?;
    let event = AuditEvent::SchedulingLinkCancelled { link_id: id };
    record(tx, unit, writer, candidate.id, event).await?;
    get(tx, unit, id).await
}

/// Ends the links sent to the candidate's email, its phone, or both, in the transaction of the
/// write that changed or cleared the key and under its candidate lock (spec §7.5).
pub(crate) async fn end_links_of_keys(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    email: bool,
    phone: bool,
    at: Timestamp,
) -> Result<(), DbError> {
    let mut channels = Vec::new();
    if email {
        channels.push(InvitationChannel::Email.as_str());
    }
    if phone {
        channels.push(InvitationChannel::Whatsapp.as_str());
        channels.push(InvitationChannel::Sms.as_str());
    }
    if channels.is_empty() {
        return Ok(());
    }
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(END_LINKS_OF_KEYS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(channels)
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(())
}
