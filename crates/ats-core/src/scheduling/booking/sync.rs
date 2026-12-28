//! `scheduling.calendar_sync`: the provider write that matches an event's state (interview
//! scheduling spec §7.6 step 5 and §7.10, ADR 0023 A4 and A6).
//!
//! A guarded transaction takes the candidate `FOR SHARE`, the interviewer lock in its shared form,
//! and the event, decides what the row needs, and claims it. No provider call runs under a lock.
//! Immediately before each call a short transaction reads again what the call rests on, and the
//! result is written only while the claim and the generation are still this run's. A run that lost
//! its claim enqueues the job again, so that a create which finished late is found.
//!
//! `sync_claim_token` of a row that is not claimed may hold one of two marks, which every new
//! generation clears: [`LOOKED_ONCE`] and [`CONFLICT_SEEN`].

use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use sqlx::{PgPool, Row as _};
use uuid::Uuid;

use super::jobs::CalendarSyncScheduler;
use super::{CalendarSync, CalendarSyncOperation, CalendarSyncReason};
use crate::ai::Clock;
use crate::auth::api_keys::Guard;
use crate::db::DbError;
use crate::ids::{
    BusinessUnitId, CandidateId, OrganizationId, ScheduledEventId, SchedulingLinkId, UserId,
};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::queue::{
    CalendarSyncInput, CalendarSyncQueue, SchedulingMessage, SchedulingMessageInput,
    SchedulingMessageQueue,
};
use crate::repo::{self, from_micros, micros, tenant_sql};
use crate::scheduling::calendar::{
    CALL_DEADLINE, CalendarError, CalendarProvider, Interval, NewEvent, ProviderEvent,
    ProviderEventId,
};
use crate::scheduling::connections::{self, CalendarProviders, Usable};
use crate::scheduling::lock::lock_interviewer_shared;
use crate::secrets::SecretKeys;
use crate::tenancy::{TenantScope, TenantTx};

/// The attempts of one generation.
const MAX_ATTEMPTS: i32 = 5;
/// How long a claim lasts. It covers the three calls of a create, each within its deadline.
const CLAIM: SignedDuration = SignedDuration::from_secs(60);
/// The wait before the second lookup of an ambiguous create.
pub const SECOND_LOOKUP: Duration = Duration::from_secs(3600);
/// The mark of a row whose first lookup of an ambiguous create found nothing.
const LOOKED_ONCE: Uuid = Uuid::from_u128(1);
/// The mark of a create whose conflict check found the interviewer busy.
const CONFLICT_SEEN: Uuid = Uuid::from_u128(2);

const SUBJECT: &str = "\
SELECT business_unit_id, candidate_id, interviewer_user_id FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND id = $2";

const LOCK_EVENT: &str = "\
SELECT e.link_id, e.status, e.provider, e.provider_account_id, e.calendar_sync,
    e.sync_operation, e.sync_generation, e.sync_attempts, e.sync_claim_token,
    (extract(epoch FROM e.sync_claimed_until) * 1000000)::bigint AS claimed_until,
    e.purge_requested_at IS NOT NULL AS purge, e.provider_event_id,
    (extract(epoch FROM e.starts_at) * 1000000)::bigint AS starts_at,
    (extract(epoch FROM e.ends_at) * 1000000)::bigint AS ends_at,
    e.confirmation_delivery
FROM scheduled_events e
WHERE /*tenant*/e.organization_id = $1 AND e.id = $2
FOR UPDATE";

const CLAIM_EVENT: &str = "\
UPDATE scheduled_events
SET calendar_sync = 'sending', sync_claim_token = $3,
    sync_claimed_until = to_timestamp($4::float8 / 1000000), sync_attempts = sync_attempts + 1
WHERE /*tenant*/organization_id = $1 AND id = $2";

/// Gives the claim back: the row is tried again.
const RELEASE: &str = "\
UPDATE scheduled_events
SET calendar_sync = 'pending', sync_claim_token = $3, sync_claimed_until = NULL
WHERE /*tenant*/organization_id = $1 AND id = $2";

/// The first lookup of an ambiguous create found nothing.
const AWAIT_SECOND_LOOKUP: &str = "\
UPDATE scheduled_events
SET calendar_sync = 'pending', sync_claim_token = $3,
    sync_claimed_until = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2";

const STORE_EVENT: &str = "\
UPDATE scheduled_events
SET provider_event_id = $3, video_url = COALESCE($4, video_url)
WHERE /*tenant*/organization_id = $1 AND id = $2";

const CLOSE: &str = "\
UPDATE scheduled_events
SET calendar_sync = $3, calendar_sync_reason = $4, sync_claim_token = NULL,
    sync_claimed_until = NULL
WHERE /*tenant*/organization_id = $1 AND id = $2";

/// The events of one account that ended for lack of its connection, in the lock order of A4.
/// A create whose start has passed stays: it would invite the candidate to the past.
const NO_CREDENTIAL: &str = "\
SELECT id FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND interviewer_user_id = $2 AND provider = $3
  AND provider_account_id = $4 AND calendar_sync = 'failed'
  AND calendar_sync_reason = 'no_credential'
  AND (sync_operation <> 'create' OR starts_at > $5::text::timestamptz)
ORDER BY id FOR UPDATE";

/// A new generation: every reset of the attempts raises it, so that erasure never takes an
/// event whose create may have been sent for one that was never sent.
const REQUEUE: &str = "\
UPDATE scheduled_events
SET calendar_sync = 'pending', calendar_sync_reason = NULL,
    sync_generation = sync_generation + 1, sync_attempts = 0, sync_claim_token = NULL
WHERE /*tenant*/organization_id = $1 AND id = $2";

const LINK_TITLE: &str = "\
SELECT title FROM scheduling_links
WHERE /*tenant*/organization_id = $1 AND id = $2";

/// What a sync needs besides the database.
#[derive(Clone)]
pub struct Settings {
    pub providers: CalendarProviders,
    pub keys: Option<Arc<SecretKeys>>,
    pub clock: Arc<dyn Clock>,
    pub lock_timeout: Duration,
}

/// The jobs a sync enqueues.
#[derive(Clone, Copy)]
pub struct Queues<'a> {
    pub sync: &'a dyn CalendarSyncScheduler,
    pub messages: &'a dyn SchedulingMessageQueue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing is left for this task.
    Done,
    /// Try again later.
    Retry,
}

/// The claimed row, as far as the provider calls need it.
struct Claim {
    token: Uuid,
    until: Timestamp,
    mark: Option<Uuid>,
    generation: i32,
    attempts: i32,
    row: Row,
}

#[derive(Clone)]
struct Row {
    id: ScheduledEventId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    interviewer: UserId,
    link: SchedulingLinkId,
    operation: CalendarSyncOperation,
    provider: String,
    account: String,
    provider_event_id: Option<ProviderEventId>,
    starts_at: Timestamp,
    ends_at: Timestamp,
    confirmation_pending: bool,
}

/// How a generation ends.
#[derive(Debug, Clone, Copy)]
enum End {
    Synced(Option<CalendarSyncReason>),
    Failed(CalendarSyncReason),
}

/// What one run of the provider calls came to.
enum Run {
    /// The create succeeded or found its event.
    Created {
        event: ProviderEvent,
        conflict: bool,
    },
    Removed,
    /// An ambiguous create that this lookup did not find.
    Absent,
    Failed {
        error: CalendarError,
        /// The conflict check of this attempt's create found the interviewer busy.
        conflict: bool,
    },
    /// What the call rests on changed, or the claim was lost.
    Stale,
}

fn unreadable(what: &'static str) -> DbError {
    DbError::from(sqlx::Error::Decode(what.into()))
}

fn scope(input: CalendarSyncInput) -> TenantScope {
    TenantScope::new(OrganizationId::from_uuid(input.organization_id))
}

async fn begin(
    pool: &PgPool,
    settings: &Settings,
    input: CalendarSyncInput,
) -> Result<TenantTx, DbError> {
    TenantTx::begin_guarded(pool, &scope(input), settings.lock_timeout).await
}

/// Queues again the `no_credential` events of an account that `interviewer` connected. The caller
/// holds the exclusive interviewer lock (ADR 0023 A4).
pub async fn requeue_no_credential(
    tx: &mut TenantTx,
    queue: &dyn CalendarSyncQueue,
    interviewer: UserId,
    provider: &str,
    provider_account_id: &str,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    let events: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(NO_CREDENTIAL))
        .bind(organization_id.as_uuid())
        .bind(interviewer.as_uuid())
        .bind(provider)
        .bind(provider_account_id)
        .bind(now.to_string())
        .fetch_all(tx.conn())
        .await?;
    for event_id in events {
        sqlx::query(&tenant_sql(REQUEUE))
            .bind(organization_id.as_uuid())
            .bind(event_id)
            .execute(tx.conn())
            .await?;
        let input = CalendarSyncInput {
            organization_id: organization_id.as_uuid(),
            event_id,
        };
        queue.enqueue(tx.conn(), &input).await?;
    }
    Ok(())
}

/// Runs one attempt of the sync of `input`.
pub async fn sync(
    pool: &PgPool,
    settings: &Settings,
    queues: Queues<'_>,
    input: CalendarSyncInput,
) -> Result<Outcome, DbError> {
    let mut tx = begin(pool, settings, input).await?;
    let claimed = claim(&mut tx, settings, queues, input).await?;
    tx.commit().await?;
    let claim = match claimed {
        Claimed::Send(claim) => *claim,
        Claimed::Done(outcome) => return Ok(outcome),
    };
    let run = match claim.row.operation {
        CalendarSyncOperation::Create => create(pool, settings, input, &claim).await?,
        CalendarSyncOperation::Delete | CalendarSyncOperation::Purge => {
            remove(pool, settings, input, &claim).await?
        }
    };
    let mut tx = begin(pool, settings, input).await?;
    let outcome = record(&mut tx, settings, queues, input, &claim, run).await?;
    tx.commit().await?;
    Ok(outcome)
}

enum Claimed {
    Send(Box<Claim>),
    Done(Outcome),
}

/// The candidate, the interviewer lock, the connection row, and the event, in the order of
/// ADR 0023 A4.
async fn lock(
    tx: &mut TenantTx,
    id: ScheduledEventId,
) -> Result<Option<(sqlx::postgres::PgRow, BusinessUnitId, CandidateId, UserId)>, DbError> {
    let organization_id = tx.organization_id();
    let subject: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(&tenant_sql(SUBJECT))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some((unit, candidate, interviewer)) = subject else {
        return Ok(None);
    };
    let unit = BusinessUnitId::from_uuid(unit);
    let candidate = CandidateId::from_uuid(candidate);
    let interviewer = UserId::from_uuid(interviewer);
    repo::candidates::get_for_share(tx, unit, candidate).await?;
    lock_interviewer_shared(tx, interviewer).await?;
    repo::booking::lock_connections(tx, &[interviewer]).await?;
    let row = sqlx::query(&tenant_sql(LOCK_EVENT))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    Ok(Some((row, unit, candidate, interviewer)))
}

async fn claim(
    tx: &mut TenantTx,
    settings: &Settings,
    queues: Queues<'_>,
    input: CalendarSyncInput,
) -> Result<Claimed, DbError> {
    let done = Ok(Claimed::Done(Outcome::Done));
    let id = ScheduledEventId::from_uuid(input.event_id);
    let Some((locked, unit, candidate, interviewer)) = lock(tx, id).await? else {
        return done;
    };
    let state: String = locked.try_get("calendar_sync")?;
    let state = CalendarSync::parse(&state).ok_or_else(|| unreadable("sync state"))?;
    if matches!(state, CalendarSync::Synced | CalendarSync::Failed) {
        return done;
    }
    let operation: String = locked.try_get("sync_operation")?;
    let operation = if locked.try_get("purge")? {
        CalendarSyncOperation::Purge
    } else {
        CalendarSyncOperation::parse(&operation).ok_or_else(|| unreadable("sync operation"))?
    };
    let now = settings.clock.now();
    let claimed_until: Option<i64> = locked.try_get("claimed_until")?;
    if let Some(until) = claimed_until.map(from_micros)
        && until > now
    {
        // A create is claimed by another run. A delete or a purge waits for an earlier claim
        // to expire, or for the time of its second lookup, and has no task of its own yet when
        // a cancel or an erasure started it.
        if operation == CalendarSyncOperation::Create {
            return Ok(Claimed::Done(Outcome::Retry));
        }
        let wait = until.duration_since(now).as_secs().saturating_add(1);
        queues
            .sync
            .enqueue_after(
                tx.conn(),
                &input,
                Duration::from_secs(u64::try_from(wait).unwrap_or(1)),
            )
            .await?;
        return done;
    }
    let provider_event_id: Option<String> = locked.try_get("provider_event_id")?;
    let confirmation: String = locked.try_get("confirmation_delivery")?;
    let row = Row {
        id,
        unit,
        candidate,
        interviewer,
        link: SchedulingLinkId::from_uuid(locked.try_get("link_id")?),
        operation,
        provider: locked.try_get("provider")?,
        account: locked.try_get("provider_account_id")?,
        provider_event_id: provider_event_id.map(ProviderEventId),
        starts_at: from_micros(locked.try_get("starts_at")?),
        ends_at: from_micros(locked.try_get("ends_at")?),
        confirmation_pending: confirmation == "pending",
    };
    let status: String = locked.try_get("status")?;
    if operation == CalendarSyncOperation::Create && status != "confirmed" {
        return done;
    }
    let attempts: i32 = locked.try_get("sync_attempts")?;
    let mark: Option<Uuid> = locked.try_get("sync_claim_token")?;
    let refused = if start_passed(&row, now) {
        Some(CalendarSyncReason::ProviderError)
    } else if usable(tx, settings, &row).await?.is_none() {
        Some(CalendarSyncReason::NoCredential)
    } else if operation == CalendarSyncOperation::Create && !has_access(tx, &row).await? {
        Some(CalendarSyncReason::AccessRevoked)
    } else if attempts >= MAX_ATTEMPTS {
        Some(CalendarSyncReason::ProviderError)
    } else {
        None
    };
    if let Some(reason) = refused {
        // An event that exists and only lacks its video link is written.
        let end = if operation == CalendarSyncOperation::Create && row.provider_event_id.is_some() {
            written_late(mark == Some(CONFLICT_SEEN))
        } else {
            End::Failed(reason)
        };
        close(tx, settings, queues, &row, end).await?;
        return done;
    }
    let token = Uuid::new_v4();
    let until = now + CLAIM;
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(CLAIM_EVENT))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(token)
        .bind(micros(until))
        .execute(tx.conn())
        .await?;
    Ok(Claimed::Send(Box::new(Claim {
        token,
        until,
        mark: mark.filter(|mark| [LOOKED_ONCE, CONFLICT_SEEN].contains(mark)),
        generation: locked.try_get("sync_generation")?,
        attempts: attempts + 1,
        row,
    })))
}

/// Whether the event is still to be created and its interview has started.
fn start_passed(row: &Row, now: Timestamp) -> bool {
    row.operation == CalendarSyncOperation::Create
        && row.provider_event_id.is_none()
        && row.starts_at <= now
}

/// The end of a create whose event exists: written, with the conflict it saw.
fn written_late(conflict: bool) -> End {
    End::Synced(conflict.then_some(CalendarSyncReason::Conflict))
}

/// The identity fence: the interviewer's connection, only while it is `active` with the event's
/// provider and account, and the deployment has a client for it.
async fn usable(
    tx: &mut TenantTx,
    settings: &Settings,
    row: &Row,
) -> Result<Option<(Arc<dyn CalendarProvider>, Usable)>, DbError> {
    let Some(keys) = &settings.keys else {
        return Ok(None);
    };
    let same = repo::booking::lock_connections(tx, &[row.interviewer])
        .await?
        .iter()
        .any(|connection| {
            connection.active
                && connection.provider == row.provider
                && connection.provider_account_id == row.account
        });
    if !same {
        return Ok(None);
    }
    let Some(used) = connections::usable(tx, keys, row.interviewer).await? else {
        return Ok(None);
    };
    Ok(settings
        .providers
        .get(used.provider)
        .map(|provider| (provider.clone(), used)))
}

async fn has_access(tx: &mut TenantTx, row: &Row) -> Result<bool, DbError> {
    Ok(
        repo::scheduling::interviewers(tx, row.unit, &[row.interviewer])
            .await?
            .iter()
            .any(|user| user.user_id == row.interviewer && user.has_access),
    )
}

/// Whether the claim is still this run's. The row stays locked until the transaction ends.
async fn still_claimed(tx: &mut TenantTx, claim: &Claim) -> Result<bool, DbError> {
    let Some((locked, ..)) = lock(tx, claim.row.id).await? else {
        return Ok(false);
    };
    Ok(
        locked.try_get::<Option<Uuid>, _>("sync_claim_token")? == Some(claim.token)
            && locked.try_get::<i32, _>("sync_generation")? == claim.generation,
    )
}

/// The last check before a provider call: the claim and the time it has left, the identity fence,
/// and for a create the interviewer's access and that the start is still ahead. A change of the
/// event's state or an erasure takes the claim.
async fn last_check(
    pool: &PgPool,
    settings: &Settings,
    input: CalendarSyncInput,
    claim: &Claim,
) -> Result<Option<(Arc<dyn CalendarProvider>, Usable)>, DbError> {
    let mut tx = begin(pool, settings, input).await?;
    let mut checked = None;
    let claimed = still_claimed(&mut tx, claim).await?;
    // Read after the locks, which may have been waited for.
    let now = settings.clock.now();
    if claimed
        && claim.until.duration_since(now)
            >= SignedDuration::try_from(CALL_DEADLINE).unwrap_or_default()
        && !start_passed(&claim.row, now)
        && (claim.row.operation != CalendarSyncOperation::Create
            || has_access(&mut tx, &claim.row).await?)
    {
        checked = usable(&mut tx, settings, &claim.row).await?;
    }
    tx.commit().await?;
    Ok(checked)
}

/// Stores what a provider call left behind (spec §7.2).
async fn record_call(
    pool: &PgPool,
    settings: &Settings,
    input: CalendarSyncInput,
    used: &Usable,
    error: Option<CalendarError>,
) {
    let context = connections::Context {
        pool,
        providers: &settings.providers,
        keys: settings.keys.as_deref(),
        guard: Guard {
            clock: settings.clock.as_ref(),
            lock_timeout: settings.lock_timeout,
        },
        trace_id: None,
    };
    if let Err(error) = connections::record_call(context, &scope(input), used, error).await {
        tracing::warn!(%error, "a calendar call was not recorded");
    }
}

/// The last check, one provider call, and what the call left behind. Evaluates to the call's
/// answer, and returns from the surrounding function when the check fails.
macro_rules! call {
    ($pool:ident, $settings:ident, $input:ident, $claim:ident,
     |$provider:ident, $used:ident| $call:expr) => {{
        let Some(($provider, $used)) = last_check($pool, $settings, $input, $claim).await? else {
            return Ok(Run::Stale);
        };
        let answer = $call.await;
        record_call(
            $pool,
            $settings,
            $input,
            &$used,
            answer.as_ref().err().copied(),
        )
        .await;
        answer
    }};
}

/// `find_event`, then the conflict check, then the create.
async fn create(
    pool: &PgPool,
    settings: &Settings,
    input: CalendarSyncInput,
    claim: &Claim,
) -> Result<Run, DbError> {
    let id = claim.row.id;
    let found = call!(pool, settings, input, claim, |provider, used| provider
        .find_event(&used.credential, id));
    match found {
        Ok(Some(event)) => {
            return Ok(Run::Created {
                event,
                conflict: claim.mark == Some(CONFLICT_SEEN),
            });
        }
        Ok(None) => {}
        Err(error) => {
            return Ok(Run::Failed {
                error,
                conflict: false,
            });
        }
    }
    let window = Interval {
        start: claim.row.starts_at,
        end: claim.row.ends_at,
    };
    let busy = call!(pool, settings, input, claim, |provider, used| provider
        .free_busy(&used.credential, window));
    // A failed read does not hold the create back, and keeps what an earlier attempt saw.
    let conflict = busy.map_or(claim.mark == Some(CONFLICT_SEEN), |busy| {
        busy.iter().any(|busy| busy.overlaps(&window))
    });
    let Some(new) = new_event(pool, settings, input, &claim.row).await? else {
        return Ok(Run::Stale);
    };
    let created = call!(pool, settings, input, claim, |provider, used| provider
        .create_event(&used.credential, &new));
    Ok(match created {
        Ok(event) => Run::Created { event, conflict },
        Err(error) => Run::Failed { error, conflict },
    })
}

async fn new_event(
    pool: &PgPool,
    settings: &Settings,
    input: CalendarSyncInput,
    row: &Row,
) -> Result<Option<NewEvent>, DbError> {
    let mut tx = begin(pool, settings, input).await?;
    let candidate = repo::candidates::get_for_share(&mut tx, row.unit, row.candidate).await?;
    let organization = repo::organizations::current(&mut tx).await?;
    let organization_id = tx.organization_id();
    let title: Option<Option<String>> = sqlx::query_scalar(&tenant_sql(LINK_TITLE))
        .bind(organization_id.as_uuid())
        .bind(row.link.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    tx.commit().await?;
    let (Some(candidate), Some(organization)) = (candidate, organization) else {
        return Ok(None);
    };
    if candidate.is_anonymized() {
        return Ok(None);
    }
    Ok(Some(NewEvent {
        scheduled_event_id: row.id,
        title: title.flatten().unwrap_or_default(),
        organization_name: organization.name,
        starts_at: row.starts_at,
        ends_at: row.ends_at,
        attendee_email: candidate.email.clone(),
    }))
}

/// The delete or the purge of the stored event, or of the one `find_event` returns.
async fn remove(
    pool: &PgPool,
    settings: &Settings,
    input: CalendarSyncInput,
    claim: &Claim,
) -> Result<Run, DbError> {
    let id = claim.row.id;
    let event = match &claim.row.provider_event_id {
        Some(event) => event.clone(),
        None => {
            let found = call!(pool, settings, input, claim, |provider, used| provider
                .find_event(&used.credential, id));
            match found {
                Ok(Some(event)) => {
                    // Kept now: the delete may fail, and a later purge need not look again.
                    store_found(pool, settings, input, claim, &event.id).await?;
                    event.id
                }
                Ok(None) => return Ok(Run::Absent),
                Err(error) => {
                    return Ok(Run::Failed {
                        error,
                        conflict: false,
                    });
                }
            }
        }
    };
    let purge = claim.row.operation == CalendarSyncOperation::Purge;
    let removed = call!(pool, settings, input, claim, |provider, used| async {
        if purge {
            provider.purge_event(&used.credential, &event).await
        } else {
            provider.delete_event(&used.credential, &event).await
        }
    });
    Ok(match removed {
        Ok(()) => Run::Removed,
        Err(error) => Run::Failed {
            error,
            conflict: false,
        },
    })
}

/// Stores the ID of the event a lookup found, while the claim is still this run's.
async fn store_found(
    pool: &PgPool,
    settings: &Settings,
    input: CalendarSyncInput,
    claim: &Claim,
    event: &ProviderEventId,
) -> Result<(), DbError> {
    let mut tx = begin(pool, settings, input).await?;
    if still_claimed(&mut tx, claim).await? {
        let organization_id = tx.organization_id();
        sqlx::query(&tenant_sql(STORE_EVENT))
            .bind(organization_id.as_uuid())
            .bind(claim.row.id.as_uuid())
            .bind(&event.0)
            .bind(None::<&str>)
            .execute(tx.conn())
            .await?;
    }
    tx.commit().await
}

/// The fenced result write.
async fn record(
    tx: &mut TenantTx,
    settings: &Settings,
    queues: Queues<'_>,
    input: CalendarSyncInput,
    claim: &Claim,
    run: Run,
) -> Result<Outcome, DbError> {
    if !still_claimed(tx, claim).await? {
        // Another writer took the row while a call ran: the next run sees what the provider
        // holds.
        queues.sync.enqueue(tx.conn(), &input).await?;
        return Ok(Outcome::Done);
    }
    let row = &claim.row;
    let organization_id = tx.organization_id();
    let spent = claim.attempts >= MAX_ATTEMPTS;
    match run {
        Run::Created { event, conflict } => {
            sqlx::query(&tenant_sql(STORE_EVENT))
                .bind(organization_id.as_uuid())
                .bind(row.id.as_uuid())
                .bind(&event.id.0)
                .bind(
                    event
                        .join_url
                        .as_deref()
                        .filter(|url| url.starts_with("https://")),
                )
                .execute(tx.conn())
                .await?;
            if event.join_url.is_none() && !spent {
                release(tx, row.id, conflict.then_some(CONFLICT_SEEN)).await?;
                return Ok(Outcome::Retry);
            }
            let reason = conflict.then_some(CalendarSyncReason::Conflict);
            close(tx, settings, queues, row, End::Synced(reason)).await?;
        }
        Run::Removed => close(tx, settings, queues, row, End::Synced(None)).await?,
        Run::Absent if claim.mark == Some(LOOKED_ONCE) => {
            let end = End::Synced(Some(CalendarSyncReason::Unverified));
            close(tx, settings, queues, row, end).await?;
        }
        Run::Absent if !spent => {
            let second = settings.clock.now()
                + SignedDuration::from_secs(SECOND_LOOKUP.as_secs().cast_signed());
            sqlx::query(&tenant_sql(AWAIT_SECOND_LOOKUP))
                .bind(organization_id.as_uuid())
                .bind(row.id.as_uuid())
                .bind(LOOKED_ONCE)
                .bind(micros(second))
                .execute(tx.conn())
                .await?;
            queues
                .sync
                .enqueue_after(tx.conn(), &input, SECOND_LOOKUP)
                .await?;
        }
        Run::Absent => {
            let end = End::Failed(CalendarSyncReason::ProviderError);
            close(tx, settings, queues, row, end).await?;
        }
        Run::Failed { error, conflict } => {
            // What this attempt saw, or an earlier one, outlives the failure.
            let mark = if conflict {
                Some(CONFLICT_SEEN)
            } else {
                claim.mark
            };
            let reason = match error {
                // A reconnect during the call left the row alone, because it was claimed: the
                // next attempt uses the new connection.
                CalendarError::NeedsReconnect { .. } => usable(tx, settings, row)
                    .await?
                    .is_none()
                    .then_some(CalendarSyncReason::NoCredential),
                CalendarError::Permanent { .. } => Some(CalendarSyncReason::ProviderError),
                CalendarError::Retryable => spent.then_some(CalendarSyncReason::ProviderError),
            };
            let Some(reason) = reason else {
                release(tx, row.id, mark).await?;
                return Ok(Outcome::Retry);
            };
            let end = if row.operation == CalendarSyncOperation::Create
                && row.provider_event_id.is_some()
            {
                written_late(mark == Some(CONFLICT_SEEN))
            } else {
                End::Failed(reason)
            };
            close(tx, settings, queues, row, end).await?;
        }
        Run::Stale => {
            // The claim still stands, so what changed is the access or the connection: the next
            // run records it.
            release(tx, row.id, claim.mark).await?;
            return Ok(Outcome::Retry);
        }
    }
    Ok(Outcome::Done)
}

async fn release(
    tx: &mut TenantTx,
    id: ScheduledEventId,
    mark: Option<Uuid>,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(RELEASE))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(mark)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Ends the generation of a locked row and, in the same transaction, writes its audit row and
/// enqueues its notice and, after a create, the confirmation.
async fn close(
    tx: &mut TenantTx,
    settings: &Settings,
    queues: Queues<'_>,
    row: &Row,
    end: End,
) -> Result<(), DbError> {
    let (state, reason) = match end {
        End::Synced(reason) => (CalendarSync::Synced, reason),
        End::Failed(reason) => (CalendarSync::Failed, Some(reason)),
    };
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(CLOSE))
        .bind(organization_id.as_uuid())
        .bind(row.id.as_uuid())
        .bind(state.as_str())
        .bind(reason.map(CalendarSyncReason::as_str))
        .execute(tx.conn())
        .await?;
    let event_id = row.id;
    let purge = row.operation == CalendarSyncOperation::Purge;
    let (event, notice) = match end {
        End::Synced(Some(CalendarSyncReason::Unverified)) => (
            AuditEvent::SchedulingProviderEventUnverified { event_id },
            Some(SchedulingMessage::Unverified),
        ),
        End::Synced(Some(CalendarSyncReason::Conflict)) => {
            (AuditEvent::SchedulingCalendarConflict { event_id }, None)
        }
        End::Synced(_) if purge => (AuditEvent::SchedulingProviderEventPurged { event_id }, None),
        End::Synced(_) => (AuditEvent::SchedulingCalendarSynced { event_id }, None),
        End::Failed(_) if purge => (
            AuditEvent::SchedulingProviderEventPurgeFailed { event_id },
            Some(SchedulingMessage::ManualCleanup),
        ),
        End::Failed(reason) => (
            AuditEvent::SchedulingCalendarSyncFailed {
                event_id,
                reason: reason.as_str(),
            },
            Some(SchedulingMessage::SyncFailed),
        ),
    };
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(row.unit),
            actor: Actor::System,
            subject: Subject::Candidate(row.candidate),
            event,
            trace_id: None,
            occurred_at: settings.clock.now(),
        },
    )
    .await?;
    let confirmation = (row.operation == CalendarSyncOperation::Create && row.confirmation_pending)
        .then_some(SchedulingMessage::Confirmation);
    for message in notice.into_iter().chain(confirmation) {
        let input = SchedulingMessageInput {
            organization_id: organization_id.as_uuid(),
            event_id: row.id.as_uuid(),
            message,
        };
        queues.messages.enqueue(tx.conn(), &input).await?;
    }
    Ok(())
}
