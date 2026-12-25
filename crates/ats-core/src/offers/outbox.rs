//! The outbox of the offers' emails and the share grants (offers spec §5.3, §5.7, §7.8).

use jiff::Timestamp;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, JobOfferId, LinkShareGrantId, UserId};
use crate::queue::{OfferEmailInput, OfferEmailQueue};
use crate::repo::{micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

use super::dispatch::{EmailKind, EmailRecipient, EmailStatus, SkipReason};
use super::{Context, OfferError};

const INSERT: &str = "\
INSERT INTO offer_emails
    (id, organization_id, business_unit_id, offer_id, kind, recipient, link_version,
     recipient_email_sha256, status, skip_reason, created_at, completed_at)
VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, $10,
    timestamptz 'epoch' + $11 * interval '1 microsecond',
    CASE WHEN $9 = 'skipped' THEN timestamptz 'epoch' + $11 * interval '1 microsecond' END)";

/// The candidate-kind emails of one offer that are not delivered yet end here; a claim in
/// flight finds its fenced result write refused.
const END_OPEN_OF_OFFER: &str = "\
UPDATE offer_emails
SET status = 'skipped', skip_reason = $4, claimed_until = NULL, claim_token = NULL,
    completed_at = timestamptz 'epoch' + $5 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND offer_id = $3
  AND kind NOT IN ('approval_request', 'offer_answered') AND status IN ('pending', 'sending')";

const END_OPEN_OF_CANDIDATE: &str = "\
UPDATE offer_emails
SET status = 'skipped', skip_reason = 'recipient_changed', claimed_until = NULL,
    claim_token = NULL, completed_at = timestamptz 'epoch' + $4 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
  AND kind NOT IN ('approval_request', 'offer_answered') AND status IN ('pending', 'sending')
  AND offer_id IN (SELECT o.id FROM job_offers o
      WHERE o.organization_id = $1 AND o.business_unit_id = $2 AND o.candidate_id = $3)";

const INSERT_GRANT: &str = "\
INSERT INTO link_share_grants
    (id, organization_id, business_unit_id, candidate_id, offer_id, link_version,
     binding_sha256, shared_by, created_at)
VALUES ($2, $1, $3, $4, $5, $6, $7, $8, timestamptz 'epoch' + $9 * interval '1 microsecond')";

struct NewEmail<'a> {
    offer: JobOfferId,
    kind: EmailKind,
    recipient: EmailRecipient,
    link_version: Option<i32>,
    binding: Option<&'a str>,
    skip: Option<SkipReason>,
}

/// Writes one row and, unless it is born `skipped`, enqueues its delivery in the transaction.
async fn insert(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    email: NewEmail<'_>,
    queue: &dyn OfferEmailQueue,
) -> Result<(), OfferError> {
    let organization_id = tx.organization_id();
    let id = Uuid::new_v4();
    let status = match email.skip {
        Some(_) => EmailStatus::Skipped,
        None => EmailStatus::Pending,
    };
    record_query(INSERT);
    sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(id)
        .bind(ctx.unit.as_uuid())
        .bind(email.offer.as_uuid())
        .bind(email.kind.as_str())
        .bind(sqlx::types::Json(email.recipient))
        .bind(email.link_version)
        .bind(email.binding)
        .bind(status.as_str())
        .bind(email.skip.map(SkipReason::as_str))
        .bind(micros(ctx.now))
        .execute(tx.conn())
        .await?;
    if email.skip.is_none() {
        let input = OfferEmailInput {
            organization_id: organization_id.as_uuid(),
            email_id: id,
        };
        queue.enqueue(tx.conn(), &input).await?;
    }
    Ok(())
}

pub(super) async fn approval_request(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    offer: JobOfferId,
    approver: UserId,
    queue: &dyn OfferEmailQueue,
) -> Result<(), OfferError> {
    let email = NewEmail {
        offer,
        kind: EmailKind::ApprovalRequest,
        recipient: EmailRecipient::User { id: approver },
        link_version: None,
        binding: None,
        skip: None,
    };
    insert(tx, ctx, email, queue).await
}

/// The `offer_sent` row of a send or a resend. A candidate without an email gets the row
/// `skipped` (`no_email`), which staff read.
pub(super) async fn offer_sent(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    offer: JobOfferId,
    link_version: i32,
    binding: &str,
    has_email: bool,
    queue: &dyn OfferEmailQueue,
) -> Result<(), OfferError> {
    let email = NewEmail {
        offer,
        kind: EmailKind::OfferSent,
        recipient: EmailRecipient::Candidate {},
        link_version: Some(link_version),
        binding: Some(binding),
        skip: (!has_email).then_some(SkipReason::NoEmail),
    };
    insert(tx, ctx, email, queue).await
}

/// The receipt of an accept, born `skipped` when it must not be emailed (§7.7 step 6).
pub(super) async fn accepted_receipt(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    offer: JobOfferId,
    link_version: i32,
    binding: &str,
    skip: Option<SkipReason>,
    queue: &dyn OfferEmailQueue,
) -> Result<(), OfferError> {
    let email = NewEmail {
        offer,
        kind: EmailKind::OfferAcceptedReceipt,
        recipient: EmailRecipient::Candidate {},
        link_version: Some(link_version),
        binding: Some(binding),
        skip,
    };
    insert(tx, ctx, email, queue).await
}

/// Tells a submitter or an approver that the candidate answered.
pub(super) async fn offer_answered(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    offer: JobOfferId,
    user: UserId,
    queue: &dyn OfferEmailQueue,
) -> Result<(), OfferError> {
    let email = NewEmail {
        offer,
        kind: EmailKind::OfferAnswered,
        recipient: EmailRecipient::User { id: user },
        link_version: None,
        binding: None,
        skip: None,
    };
    insert(tx, ctx, email, queue).await
}

pub(super) async fn end_open(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    offer: JobOfferId,
    reason: SkipReason,
    at: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(END_OPEN_OF_OFFER))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(offer.as_uuid())
        .bind(reason.as_str())
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(super) async fn end_open_of_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    at: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(END_OPEN_OF_CANDIDATE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(super) struct NewGrant<'a> {
    pub candidate: CandidateId,
    pub offer: JobOfferId,
    pub link_version: i32,
    pub binding: &'a str,
    pub shared_by: UserId,
}

pub(super) async fn insert_grant(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    grant: NewGrant<'_>,
) -> Result<LinkShareGrantId, DbError> {
    let organization_id = tx.organization_id();
    let id = LinkShareGrantId::new();
    record_query(INSERT_GRANT);
    sqlx::query(INSERT_GRANT)
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(ctx.unit.as_uuid())
        .bind(grant.candidate.as_uuid())
        .bind(grant.offer.as_uuid())
        .bind(grant.link_version)
        .bind(grant.binding)
        .bind(grant.shared_by.as_uuid())
        .bind(micros(ctx.now))
        .execute(tx.conn())
        .await?;
    Ok(id)
}
