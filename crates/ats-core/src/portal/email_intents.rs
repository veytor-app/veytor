//! What a portal email still owes after the transaction that caused it (consent and privacy spec
//! §7.3, §7.9). The intent is committed with the link or the request, so neither a crash nor a
//! lost database answer loses it. It holds identifiers only: never a token, an address or a
//! message.
//!
//! - A sign-in link: [`record_link_sent`] deletes the intent and writes `portal.link_sent` in one
//!   transaction, so repeating it writes nothing. An intent that outlives
//!   [`LINK_SEND_UNKNOWN_AFTER`] is one whose outcome nobody knows: the sweep writes
//!   `portal.link_send_unknown`.
//! - A request's confirmation or resolution email: [`deliver_confirmation`] and
//!   [`deliver_resolution`] claim the intent before they send, so each leaves at most once.
//!   Resolving a request drops the confirmation it still owes.

use jiff::{SignedDuration, Timestamp};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::ai::clock::Clock;
use crate::candidates::identity::DigestKeys;
use crate::db::DbError;
use crate::email::EmailSender;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId, PortalLinkId};
use crate::portal::emails::{self, ReviewNotification};
use crate::portal::overview;
use crate::privacy::audit::{Actor, AuditEvent, LinkReason, NewAuditEntry, Subject, TraceId};
use crate::repo::{self, micros, record_query, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// Well beyond any provider timeout: an intent this old belongs to a sender that is gone.
pub const LINK_SEND_UNKNOWN_AFTER: SignedDuration = SignedDuration::from_hours(1);
/// How long a request's email waits for the call that owes it before the sweep sends it.
pub const REVIEW_EMAIL_DUE_AFTER: SignedDuration = SignedDuration::from_mins(1);
/// How long after its start a sweep run of the worker still starts a send. It is shorter than
/// the provider's timeout, so a slow provider normally costs the every-minute job one run.
pub const SWEEP_SENDS_FOR: SignedDuration = SignedDuration::from_secs(20);
/// The most sign-in links one sweep settles, and the most request emails of both kinds
/// together.
const SWEEP_BATCH: i64 = 500;

const SIGN_IN_LINK: &str = "sign_in_link";
const REQUEST_CONFIRMATION: &str = "request_confirmation";
const REQUEST_RESOLUTION: &str = "request_resolution";

const INSERT: &str = "INSERT INTO portal_email_intents
    (id, organization_id, business_unit_id, candidate_id, kind, created_at)
VALUES ($2, $1, $3, $4, $5, to_timestamp($6::float8 / 1000000))";

const TAKE: &str = "DELETE FROM portal_email_intents
WHERE /*tenant*/organization_id = $1 AND id = $2 AND kind = $3
RETURNING business_unit_id, candidate_id";

const FIND: &str = "SELECT business_unit_id, candidate_id FROM portal_email_intents
WHERE /*tenant*/organization_id = $1 AND id = $2 AND kind = $3";

const DELETE_OF_CANDIDATE: &str = "DELETE FROM portal_email_intents
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";

const DUE: &str = "SELECT organization_id, id, kind FROM portal_email_intents
WHERE kind = ANY($1) AND created_at <= to_timestamp($2::float8 / 1000000)
ORDER BY created_at
LIMIT $3";

async fn insert(
    tx: &mut TenantTx,
    kind: &str,
    id: Uuid,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    record_query(INSERT);
    sqlx::query(INSERT)
        .bind(tx.organization_id().as_uuid())
        .bind(id)
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(kind)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Records that a sign-in link is about to be emailed, in the link's transaction.
pub(crate) async fn expect_link_send(
    tx: &mut TenantTx,
    link: PortalLinkId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    insert(tx, SIGN_IN_LINK, link.as_uuid(), unit, candidate, now).await
}

/// Records that a request is owed its confirmation, in the request's transaction.
pub async fn expect_confirmation(
    tx: &mut TenantTx,
    request: Uuid,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    insert(tx, REQUEST_CONFIRMATION, request, unit, candidate, now).await
}

/// In the transaction that resolves a request: its confirmation is no longer owed, so no
/// confirmation send starts after the resolution. One that is already being sent can still
/// arrive after "resolved".
pub async fn forget_confirmation(tx: &mut TenantTx, request: Uuid) -> Result<(), DbError> {
    take(tx, REQUEST_CONFIRMATION, request).await?;
    Ok(())
}

/// Records that a resolved request is owed its email, in the transaction that resolves it and
/// after [`forget_confirmation`]: a request has one intent at a time.
pub async fn expect_resolution(
    tx: &mut TenantTx,
    request: Uuid,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    insert(tx, REQUEST_RESOLUTION, request, unit, candidate, now).await
}

/// Deletes the intent and returns whose it was; `None` when it is settled already.
async fn take(
    tx: &mut TenantTx,
    kind: &str,
    id: Uuid,
) -> Result<Option<(BusinessUnitId, CandidateId)>, DbError> {
    let row = sqlx::query(&tenant_sql(TAKE))
        .bind(tx.organization_id().as_uuid())
        .bind(id)
        .bind(kind)
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        Ok((
            BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
            CandidateId::from_uuid(row.try_get("candidate_id")?),
        ))
    })
    .transpose()
}

/// Settles a link's intent, writing `event` if the intent was still open.
async fn settle_link(
    pool: &PgPool,
    organization: OrganizationId,
    link: PortalLinkId,
    event: Option<AuditEvent>,
    now: Timestamp,
    trace_id: Option<TraceId>,
) -> Result<bool, DbError> {
    let mut tx = TenantTx::begin(pool, &TenantScope::new(organization)).await?;
    let Some((unit, candidate)) = take(&mut tx, SIGN_IN_LINK, link.as_uuid()).await? else {
        return Ok(false);
    };
    if let Some(event) = event {
        repo::audit_logs::append(
            &mut tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: Actor::System,
                subject: Subject::Candidate(candidate),
                event,
                trace_id,
                occurred_at: now,
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// The provider accepted the link's email: writes `portal.link_sent`, once however often it is
/// called.
pub async fn record_link_sent(
    pool: &PgPool,
    organization: OrganizationId,
    link: PortalLinkId,
    now: Timestamp,
    trace_id: Option<TraceId>,
) -> Result<(), DbError> {
    let event = AuditEvent::PortalLinkSent {
        link_id: link,
        reason: LinkReason::SignIn,
    };
    settle_link(pool, organization, link, Some(event), now, trace_id).await?;
    Ok(())
}

/// The link's email definitely did not leave: nothing is owed.
pub async fn drop_link_send(
    pool: &PgPool,
    organization: OrganizationId,
    link: PortalLinkId,
    now: Timestamp,
) -> Result<(), DbError> {
    settle_link(pool, organization, link, None, now, None).await?;
    Ok(())
}

/// What a request's email is sent with.
pub struct Confirmations<'a> {
    pub keys: &'a DigestKeys,
    pub sender: &'a dyn EmailSender,
    pub public_origin: &'a str,
}

/// Sends the confirmation the request `request` is still owed, if any. The claim commits before
/// the send, so a failed or repeated send never confirms twice. The message goes to the address
/// the candidate holds now, and not at all when the portal withholds the request from them.
pub async fn deliver_confirmation(
    pool: &PgPool,
    with: &Confirmations<'_>,
    organization: OrganizationId,
    request: Uuid,
    now: Timestamp,
) -> Result<(), DbError> {
    let kind = ReviewNotification::Received;
    deliver(pool, with, kind, organization, request, now).await
}

/// Sends the email a resolved request is still owed, under the rules of [`deliver_confirmation`].
pub async fn deliver_resolution(
    pool: &PgPool,
    with: &Confirmations<'_>,
    organization: OrganizationId,
    request: Uuid,
    now: Timestamp,
) -> Result<(), DbError> {
    let kind = ReviewNotification::Resolved;
    deliver(pool, with, kind, organization, request, now).await
}

async fn deliver(
    pool: &PgPool,
    with: &Confirmations<'_>,
    notification: ReviewNotification,
    organization: OrganizationId,
    request: Uuid,
    now: Timestamp,
) -> Result<(), DbError> {
    let kind = match notification {
        ReviewNotification::Received => REQUEST_CONFIRMATION,
        ReviewNotification::Resolved => REQUEST_RESOLUTION,
    };
    let mut tx = TenantTx::begin_read_committed(pool, &TenantScope::new(organization)).await?;
    let row = sqlx::query(&tenant_sql(FIND))
        .bind(organization.as_uuid())
        .bind(request)
        .bind(kind)
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(());
    };
    let unit = BusinessUnitId::from_uuid(row.try_get("business_unit_id")?);
    let candidate = CandidateId::from_uuid(row.try_get("candidate_id")?);
    // A timeout rolls back and leaves the intent for the next sweep.
    super::bound_candidate_lock_wait(tx.conn(), pool).await?;
    // The candidate before the intent, the order erasure takes them in.
    let candidate = repo::candidates::get_for_update(&mut tx, unit, candidate).await?;
    if take(&mut tx, kind, request).await?.is_none() {
        return Ok(());
    }
    let mut message = None;
    if let Some(candidate) = candidate.filter(|candidate| !candidate.is_anonymized())
        && let Some(to) = &candidate.email
        && !overview::withheld_from(&mut tx, with.keys, &candidate, request, now).await?
        && let Some(organization) = repo::organizations::current(&mut tx).await?
    {
        message = emails::review_notification(
            notification,
            request,
            to,
            candidate.locale,
            with.public_origin,
            &organization.slug,
        )
        .inspect_err(|error| {
            tracing::warn!(request_id = %request, outcome = error.kind(), "privacy request email failed");
        })
        .ok();
    }
    tx.commit().await?;
    if let Some(message) = message
        && let Err(error) = with.sender.send(message).await
    {
        tracing::warn!(request_id = %request, outcome = error.kind(), "privacy request email failed");
    }
    Ok(())
}

/// Erasure: an erased candidate is owed no email.
pub(crate) async fn forget_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(DELETE_OF_CANDIDATE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// System scope: the intents of `kinds` created at or before `before`, oldest first.
async fn due(
    pool: &PgPool,
    kinds: &[&str],
    before: Timestamp,
) -> Result<Vec<(OrganizationId, Uuid, String)>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let rows = sqlx::query(DUE)
        .bind(kinds)
        .bind(micros(before))
        .bind(SWEEP_BATCH)
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;
    rows.iter()
        .map(|row| {
            Ok((
                OrganizationId::from_uuid(row.try_get("organization_id")?),
                row.try_get("id")?,
                row.try_get("kind")?,
            ))
        })
        .collect()
}

/// Records as unknown every link whose sender is gone, and sends the request emails nothing has
/// sent. Without `confirmations` (no email configured) those stay. No send starts once
/// `sends_for` has passed on `clock`: the rest stay unclaimed for the next run. An intent that
/// fails stays and does not stop the others; the first failure is returned at the end.
pub async fn sweep(
    pool: &PgPool,
    confirmations: Option<&Confirmations<'_>>,
    clock: &dyn Clock,
    sends_for: SignedDuration,
) -> Result<(), DbError> {
    let now = clock.now();
    let last_start = now.checked_add(sends_for).unwrap_or(Timestamp::MAX);
    let before = |age| now.checked_sub(age).unwrap_or(Timestamp::MIN);
    let mut failed = None;
    let links = due(pool, &[SIGN_IN_LINK], before(LINK_SEND_UNKNOWN_AFTER)).await?;
    for (organization, id, _) in links {
        let link = PortalLinkId::from_uuid(id);
        let event = AuditEvent::PortalLinkSendUnknown {
            link_id: link,
            reason: LinkReason::SignIn,
        };
        if let Err(error) = settle_link(pool, organization, link, Some(event), now, None).await {
            tracing::warn!(
                organization_id = %organization,
                link_id = %id,
                "settling a portal link intent failed"
            );
            failed.get_or_insert(error);
        }
    }
    if let Some(with) = confirmations {
        let kinds = [REQUEST_CONFIRMATION, REQUEST_RESOLUTION];
        for (organization, request, kind) in
            due(pool, &kinds, before(REVIEW_EMAIL_DUE_AFTER)).await?
        {
            let now = clock.now();
            if now >= last_start {
                break;
            }
            let notification = if kind == REQUEST_RESOLUTION {
                ReviewNotification::Resolved
            } else {
                ReviewNotification::Received
            };
            if let Err(error) = deliver(pool, with, notification, organization, request, now).await
            {
                tracing::warn!(
                    organization_id = %organization,
                    request_id = %request,
                    "delivering a portal request email failed"
                );
                failed.get_or_insert(error);
            }
        }
    }
    failed.map_or(Ok(()), Err)
}
