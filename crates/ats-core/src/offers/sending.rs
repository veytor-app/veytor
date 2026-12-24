//! Send, resend, share, and what a correction of the contact does to them (offers spec §7.6,
//! §7.16; ADR 0015 A1). Each locks the candidate `FOR UPDATE`, then the application, then the
//! offer.

use jiff::Timestamp;

use crate::db::DbError;
use crate::ids::{ApplicationId, BusinessUnitId, CandidateId, JobOfferId};
use crate::privacy::audit::AuditEvent;
use crate::queue::OfferEmailQueue;
use crate::repo::candidates::{Candidate, CreatedBy};
use crate::repo::{micros, tenant_sql};
use crate::tenancy::TenantTx;

use super::dispatch::SkipReason;
use super::outbox::{self, NewGrant};
use super::repository::{self, Row};
use super::transitions::{
    Lock, activity, locate, lock_candidate, lock_offer, record, require_not_rejected,
    require_open_opening,
};
use super::{Context, OfferError, OfferStatus, contact_binding};

/// The dispatch lock (§7.3) and the first link, in one statement.
const SEND: &str = "\
UPDATE job_offers
SET status = 'sent_to_candidate', link_version = 1, link_delivery = $5,
    recipient_email_sha256 = $6, provenance_email_sha256 = $6,
    recipient_authorized_by = $7, recipient_authorized_sha256 = $8,
    expires_in_days = $10,
    sent_at = timestamptz 'epoch' + $9 * interval '1 microsecond',
    expires_at = timestamptz 'epoch' + $9 * interval '1 microsecond'
                 + $10 * interval '24 hours',
    updated_at = timestamptz 'epoch' + $9 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND revision = $4
  AND status = 'approved'
  AND cardinality(approver_user_ids) > 0
  AND cardinality(approver_user_ids) =
      (SELECT count(*) FROM offer_approvals a
       WHERE a.organization_id = job_offers.organization_id AND a.offer_id = job_offers.id
         AND a.revision = job_offers.revision AND a.decision = 'approved'
         AND a.approver_user_id = ANY(job_offers.approver_user_ids)
         AND a.letter_sha256 = job_offers.letter_sha256)
  AND NOT EXISTS (SELECT 1 FROM offer_approvals a
       WHERE a.organization_id = job_offers.organization_id AND a.offer_id = job_offers.id
         AND a.revision = job_offers.revision AND a.decision IS DISTINCT FROM 'approved')";

/// A new link version for a sent offer. The first-send provenance is never written again.
const REDISPATCH: &str = "\
UPDATE job_offers
SET link_version = link_version + 1, link_delivery = $4, recipient_email_sha256 = $5,
    share_grant_id = $6,
    recipient_authorized_by = COALESCE($7, recipient_authorized_by),
    recipient_authorized_sha256 = COALESCE($8, recipient_authorized_sha256),
    expires_in_days = $10,
    expires_at = timestamptz 'epoch' + $9 * interval '1 microsecond'
                 + $10 * interval '24 hours',
    updated_at = timestamptz 'epoch' + $9 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND status = 'sent_to_candidate'";

/// Ends every link of the candidate's offers that could still work: sent ones, and answered ones
/// inside their 30-day read window.
const END_LINKS: &str = "\
UPDATE job_offers
SET link_version = link_version + 1,
    updated_at = timestamptz 'epoch' + $4 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND (status = 'sent_to_candidate'
       OR (status IN ('accepted', 'declined') AND answered_at >=
           timestamptz 'epoch' + $4 * interval '1 microsecond' - interval '30 days'))";

/// The offer, its candidate, and its status, under the locks of a dispatch.
struct Held {
    candidate: Candidate,
    application: ApplicationId,
    row: Row,
    status: OfferStatus,
}

async fn hold(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
    required: OfferStatus,
) -> Result<Held, OfferError> {
    let located = locate(tx, ctx, id).await?;
    let application = ApplicationId::from_uuid(located.application_id);
    let candidate = lock_candidate(
        tx,
        ctx,
        CandidateId::from_uuid(located.candidate_id),
        Lock::Update,
    )
    .await?;
    repository::application(tx, ctx.unit, application, true)
        .await?
        .ok_or(OfferError::NotFound)?;
    let row = lock_offer(tx, ctx, id).await?;
    let status = row.status()?;
    if status != required {
        return Err(OfferError::State(status));
    }
    Ok(Held {
        candidate,
        application,
        row,
        status,
    })
}

/// The contact to dispatch to. When it is not the one the approval stands for, only a user may
/// go on, and the offer records who (§7.6, **The recipient approved**).
struct Recipient {
    binding: String,
    changed: bool,
    authorized_by: Option<crate::ids::UserId>,
}

fn recipient(
    tx: &TenantTx,
    ctx: &Context<'_>,
    candidate: &Candidate,
    row: &Row,
) -> Result<Recipient, OfferError> {
    let binding = contact_binding(ctx.keys, tx.organization_id(), candidate);
    let changed = row.approved_recipient_sha256.as_deref() != Some(binding.as_str());
    let authorized_by = match ctx.actor {
        _ if !changed => None,
        CreatedBy::User(user) => Some(user),
        CreatedBy::ApiKey(_) | CreatedBy::Candidate(_) => {
            return Err(OfferError::RecipientChangeNeedsUser);
        }
    };
    Ok(Recipient {
        binding,
        changed,
        authorized_by,
    })
}

fn delivery(candidate: &Candidate) -> &'static str {
    if candidate.email.is_some() {
        "email"
    } else {
        "no_email"
    }
}

/// `approved` → `sent_to_candidate`, behind the dispatch lock, with its link and its email.
pub async fn send(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
    expires_in_days: Option<u8>,
    emails: &dyn OfferEmailQueue,
) -> Result<(), OfferError> {
    let held = hold(tx, ctx, id, OfferStatus::Approved).await?;
    require_not_rejected(tx, ctx, held.application).await?;
    require_open_opening(tx, ctx, &held.row).await?;
    let to = recipient(tx, ctx, &held.candidate, &held.row)?;
    let days = expires_in_days.map_or(held.row.expires_in_days, i16::from);
    let organization_id = tx.organization_id();
    let done = sqlx::query(&tenant_sql(SEND))
        .bind(organization_id.as_uuid())
        .bind(ctx.unit.as_uuid())
        .bind(held.row.id)
        .bind(held.row.revision)
        .bind(delivery(&held.candidate))
        .bind(&to.binding)
        .bind(to.authorized_by.map(|user| user.as_uuid()))
        .bind(to.authorized_by.map(|_| to.binding.as_str()))
        .bind(micros(ctx.now))
        .bind(days)
        .execute(tx.conn())
        .await?;
    if done.rows_affected() != 1 {
        return Err(OfferError::State(held.status));
    }
    outbox::offer_sent(
        tx,
        ctx,
        id,
        1,
        &to.binding,
        held.candidate.email.is_some(),
        emails,
    )
    .await?;
    activity(tx, ctx, &held.candidate).await?;
    let event = AuditEvent::OfferSent {
        offer_id: id,
        link_version: 1,
        recipient_changed_since_approval: to.changed,
    };
    record(tx, ctx, held.candidate.id, event).await
}

/// A new link to the candidate's current contact, which also revives an expired offer.
pub async fn resend(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
    expires_in_days: Option<u8>,
    emails: &dyn OfferEmailQueue,
) -> Result<(), OfferError> {
    let held = hold(tx, ctx, id, OfferStatus::SentToCandidate).await?;
    let to = recipient(tx, ctx, &held.candidate, &held.row)?;
    let link_version = held.row.link_version + 1;
    outbox::end_open(tx, ctx.unit, id, SkipReason::LinkSuperseded, ctx.now).await?;
    redispatch(
        tx,
        ctx,
        &held,
        Redispatch {
            delivery: delivery(&held.candidate),
            binding: &to.binding,
            grant: None,
            authorized_by: to.authorized_by,
            expires_in_days,
        },
    )
    .await?;
    outbox::offer_sent(
        tx,
        ctx,
        id,
        link_version,
        &to.binding,
        held.candidate.email.is_some(),
        emails,
    )
    .await?;
    activity(tx, ctx, &held.candidate).await?;
    let event = AuditEvent::OfferResent {
        offer_id: id,
        link_version,
        recipient_changed_since_approval: to.changed,
    };
    record(tx, ctx, held.candidate.id, event).await
}

/// What a share hands back: the link version to derive the URL from, after the commit.
#[derive(Debug, Clone, Copy)]
pub struct Shared {
    pub offer_id: JobOfferId,
    pub link_version: i32,
}

/// The offer of the unit, whose candidate is still there: the check of a share that no phone can
/// carry yet, so that it answers for a missing offer and an anonymized candidate as a share does.
pub async fn ensure_shareable_candidate(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
) -> Result<(), OfferError> {
    let row = locate(tx, ctx, id).await?;
    let candidate = CandidateId::from_uuid(row.candidate_id);
    lock_candidate(tx, ctx, candidate, Lock::Share).await?;
    Ok(())
}

/// A named user's statement that the person they hand the link to is the candidate (§7.16).
/// Only a user may share; the caller refuses every other principal first.
pub async fn share(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    id: JobOfferId,
    shared_by: crate::ids::UserId,
    expires_in_days: Option<u8>,
) -> Result<Shared, OfferError> {
    let held = hold(tx, ctx, id, OfferStatus::SentToCandidate).await?;
    let binding = contact_binding(ctx.keys, tx.organization_id(), &held.candidate);
    let link_version = held.row.link_version + 1;
    let grant = outbox::insert_grant(
        tx,
        ctx,
        NewGrant {
            candidate: held.candidate.id,
            offer: id,
            link_version,
            binding: &binding,
            shared_by,
        },
    )
    .await?;
    outbox::end_open(tx, ctx.unit, id, SkipReason::LinkSuperseded, ctx.now).await?;
    redispatch(
        tx,
        ctx,
        &held,
        Redispatch {
            delivery: "shared",
            binding: &binding,
            grant: Some(grant),
            authorized_by: None,
            expires_in_days,
        },
    )
    .await?;
    activity(tx, ctx, &held.candidate).await?;
    let event = AuditEvent::OfferShared {
        offer_id: id,
        share_grant_id: grant,
    };
    record(tx, ctx, held.candidate.id, event).await?;
    Ok(Shared {
        offer_id: id,
        link_version,
    })
}

struct Redispatch<'a> {
    delivery: &'static str,
    binding: &'a str,
    grant: Option<crate::ids::LinkShareGrantId>,
    authorized_by: Option<crate::ids::UserId>,
    expires_in_days: Option<u8>,
}

async fn redispatch(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    held: &Held,
    to: Redispatch<'_>,
) -> Result<(), OfferError> {
    let organization_id = tx.organization_id();
    let days = to
        .expires_in_days
        .map_or(held.row.expires_in_days, i16::from);
    let done = sqlx::query(&tenant_sql(REDISPATCH))
        .bind(organization_id.as_uuid())
        .bind(ctx.unit.as_uuid())
        .bind(held.row.id)
        .bind(to.delivery)
        .bind(to.binding)
        .bind(to.grant.map(|grant| grant.as_uuid()))
        .bind(to.authorized_by.map(|user| user.as_uuid()))
        .bind(to.authorized_by.map(|_| to.binding))
        .bind(micros(ctx.now))
        .bind(days)
        .execute(tx.conn())
        .await?;
    if done.rows_affected() != 1 {
        return Err(OfferError::State(held.status));
    }
    Ok(())
}

/// Ends the offer links and the queued emails of a candidate whose contact binding changed. The
/// candidate key writer calls it, under the candidate lock of its write.
pub async fn correct_links(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    at: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(END_LINKS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    outbox::end_open_of_candidate(tx, unit, candidate, at).await
}
