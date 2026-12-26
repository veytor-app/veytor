//! Offers as staff read them (spec §7.2, **The offer response**) and their pay findings (§7.4).

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use uuid::Uuid;

use crate::candidates::identity::DigestKeys;
use crate::country_packs::CountryCode;
use crate::ids::{ApplicationId, BusinessUnitId, JobId, JobOfferId, OrganizationId, UserId};
use crate::jobs::SalaryPeriod;
use crate::repo;
use crate::repo::candidates::Candidate;
use crate::repo::from_micros;
use crate::repo::jobs::Job;
use crate::tenancy::TenantTx;

use super::dispatch::{EmailKind, EmailStatus, LinkDelivery, SkipReason};
use super::letter;
use super::repository::{self, ApprovalRow, Row, timestamp};
use super::{OfferError, OfferStatus, Submitter, contact_binding};

/// A warning or note for the approvers about the pay (§7.4). It never blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayFinding {
    OutsideJobRange,
    CurrencyDiffers,
    PeriodDiffers,
    JobHasNoRange,
}

impl PayFinding {
    pub fn code(self) -> &'static str {
        match self {
            Self::OutsideJobRange => "offer.pay.outside_job_range",
            Self::CurrencyDiffers => "offer.pay.currency_differs",
            Self::PeriodDiffers => "offer.pay.period_differs",
            Self::JobHasNoRange => "offer.pay.job_has_no_range",
        }
    }

    pub fn severity(self) -> &'static str {
        match self {
            Self::OutsideJobRange => "warn",
            _ => "info",
        }
    }
}

/// The findings of an offer's pay against its job's salary range. An offer without a base salary
/// has none.
pub fn pay_findings(
    job_currency: &str,
    job_range: Option<(i64, i64, SalaryPeriod)>,
    currency: Option<&str>,
    base: Option<i64>,
    period: Option<&str>,
) -> Vec<PayFinding> {
    let (Some(currency), Some(base), Some(period)) = (currency, base, period) else {
        return Vec::new();
    };
    let Some((min, max, job_period)) = job_range else {
        return vec![PayFinding::JobHasNoRange];
    };
    if currency != job_currency {
        vec![PayFinding::CurrencyDiffers]
    } else if period != job_period.as_str() {
        vec![PayFinding::PeriodDiffers]
    } else if base < min || base > max {
        vec![PayFinding::OutsideJobRange]
    } else {
        Vec::new()
    }
}

#[derive(Debug, Clone)]
pub struct ApprovalView {
    pub user_id: UserId,
    pub display_name: String,
    pub revision: i32,
    pub decision: Option<String>,
    pub decided_at: Option<Timestamp>,
    pub comment: Option<String>,
    pub self_approved: bool,
}

/// Who the approvers approve the offer for. `email` is unmasked: the caller masks it.
#[derive(Clone)]
pub struct Recipient {
    pub has_email: bool,
    pub email: Option<String>,
    pub tag: Option<String>,
    pub changed_since_submission: bool,
}

/// One offer with everything a response holds. It is personal data: it has no `Debug`.
#[derive(Clone)]
pub struct OfferView {
    pub id: JobOfferId,
    pub business_unit_id: BusinessUnitId,
    pub application_id: ApplicationId,
    pub job_id: JobId,
    pub candidate_id: Uuid,
    /// Unmasked: the caller masks it.
    pub candidate_name: Option<String>,
    pub job_opening_id: Uuid,
    pub status: OfferStatus,
    pub revision: i32,
    pub contract_type: String,
    pub contract_type_label: String,
    pub start_date: Option<String>,
    pub currency: Option<String>,
    pub base_salary_cents: Option<i64>,
    pub salary_period: Option<String>,
    pub sign_on_bonus_cents: Option<i64>,
    pub variable_pay_target_cents: Option<i64>,
    pub additional_terms: Option<String>,
    pub letter_body: Option<String>,
    pub rendered_letter: Option<String>,
    pub letter_sha256: Option<String>,
    pub pay_findings: Vec<PayFinding>,
    pub approvers: Vec<ApprovalView>,
    pub approvals_history: Vec<ApprovalView>,
    pub submitted_by: Option<Submitter>,
    pub submitted_at: Option<Timestamp>,
    pub recipient: Recipient,
    pub approved_at: Option<Timestamp>,
    pub expires_in_days: i16,
    pub sent_at: Option<Timestamp>,
    pub expires_at: Option<Timestamp>,
    pub link_delivery: Option<LinkDelivery>,
    pub answer: Option<StaffAnswer>,
    /// The candidate's emails about the offer, oldest first.
    pub deliveries: Vec<Delivery>,
    pub created_by: serde_json::Value,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// The candidate's answer as staff read it (§7.2). Personal data.
#[derive(Clone)]
pub struct StaffAnswer {
    pub status: OfferStatus,
    pub at: Timestamp,
    pub signature_name: Option<String>,
    pub decline_reason: Option<String>,
    pub decline_note: Option<String>,
}

/// The outcome of one email of the candidate (§7.16, **What staff and the candidate see**).
#[derive(Clone)]
pub struct Delivery {
    pub kind: EmailKind,
    pub status: EmailStatus,
    pub skip_reason: Option<SkipReason>,
    /// When it ended, or when it was queued while it has not.
    pub at: Timestamp,
}

pub struct OfferPage {
    pub items: Vec<OfferView>,
    pub next_cursor: Option<String>,
}

/// The opaque tag of the recipient frozen at submission; none in `draft`.
pub(super) fn recipient_tag(
    keys: &DigestKeys,
    organization: OrganizationId,
    row: &Row,
) -> Option<String> {
    let binding = row.submitted_recipient_sha256.as_deref()?;
    Some(URL_SAFE_NO_PAD.encode(keys.offer_recipient_tag(
        organization,
        row.id,
        row.revision,
        binding,
    )))
}

fn approval_view(row: &ApprovalRow) -> ApprovalView {
    ApprovalView {
        user_id: UserId::from_uuid(row.approver_user_id),
        display_name: row.display_name.clone(),
        revision: row.revision,
        decision: row.decision.clone(),
        decided_at: timestamp(row.decided_at),
        comment: row.comment.clone(),
        self_approved: row.self_approved,
    }
}

async fn assemble(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    rows: Vec<Row>,
) -> Result<Vec<OfferView>, OfferError> {
    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let approvals = repository::approvals(tx, &ids).await?;
    let offer_ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let deliveries = repository::deliveries(tx, &offer_ids).await?;
    let answers = repository::answers(tx, &offer_ids).await?;
    let mut jobs: HashMap<Uuid, Job> = HashMap::new();
    let mut candidates: HashMap<Uuid, Candidate> = HashMap::new();
    let mut names: HashMap<Uuid, String> = HashMap::new();
    let organization = tx.organization_id();
    let mut views = Vec::with_capacity(rows.len());
    for row in rows {
        let unit = BusinessUnitId::from_uuid(row.business_unit_id);
        let status = row.status()?;
        if let Entry::Vacant(slot) = jobs.entry(row.job_id) {
            let job = repo::jobs::get(tx, unit, JobId::from_uuid(row.job_id))
                .await?
                .ok_or(OfferError::NotFound)?;
            slot.insert(job);
        }
        if let Entry::Vacant(slot) = candidates.entry(row.candidate_id) {
            let id = crate::ids::CandidateId::from_uuid(row.candidate_id);
            let candidate = repo::candidates::get(tx, unit, id)
                .await?
                .ok_or(OfferError::NotFound)?;
            slot.insert(candidate);
        }
        let job = &jobs[&row.job_id];
        let candidate = &candidates[&row.candidate_id];
        let of_offer = approvals.iter().filter(|a| a.offer_id == row.id);
        let (approvers, history): (Vec<ApprovalView>, Vec<ApprovalView>) =
            if status == OfferStatus::Draft {
                let mut chosen = Vec::with_capacity(row.approver_user_ids.len());
                for id in &row.approver_user_ids {
                    if !names.contains_key(id) {
                        let user = repo::users::get(tx, UserId::from_uuid(*id)).await?;
                        names.insert(*id, user.map(|u| u.display_name).unwrap_or_default());
                    }
                    chosen.push(ApprovalView {
                        user_id: UserId::from_uuid(*id),
                        display_name: names[id].clone(),
                        revision: row.revision,
                        decision: None,
                        decided_at: None,
                        comment: None,
                        self_approved: false,
                    });
                }
                (chosen, of_offer.map(approval_view).collect())
            } else {
                let (current, earlier): (Vec<_>, Vec<_>) =
                    of_offer.partition(|a| a.revision == row.revision);
                (
                    current.into_iter().map(approval_view).collect(),
                    earlier.into_iter().map(approval_view).collect(),
                )
            };
        let country: CountryCode = job.content.location.country;
        let contract_type_label = row.terms_snapshot.as_ref().map_or_else(
            || {
                letter::contract_label(country, &row.contract_type, job.content.language)
                    .unwrap_or_default()
            },
            |terms| terms.0.contract_type_label.clone(),
        );
        let binding = contact_binding(keys, organization, candidate);
        let recipient = Recipient {
            has_email: candidate.email.is_some(),
            email: candidate.email.clone(),
            tag: recipient_tag(keys, organization, &row),
            changed_since_submission: row
                .submitted_recipient_sha256
                .as_deref()
                .is_some_and(|submitted| submitted != binding),
        };
        let findings = pay_findings(
            job.content.currency.as_str(),
            job.content
                .salary
                .map(|s| (s.min_minor_units, s.max_minor_units, s.period)),
            row.currency.as_deref(),
            row.base_salary_cents,
            row.salary_period.as_deref(),
        );
        let answer = match answers.iter().find(|answer| answer.id == row.id) {
            Some(answer) => Some(StaffAnswer {
                status: OfferStatus::parse(&answer.status).ok_or(OfferError::NotFound)?,
                at: from_micros(answer.answered_at),
                signature_name: answer.signature_name.clone(),
                decline_reason: answer.decline_reason.clone(),
                decline_note: answer.decline_note.clone(),
            }),
            None => None,
        };
        views.push(OfferView {
            answer,
            id: JobOfferId::from_uuid(row.id),
            business_unit_id: unit,
            application_id: ApplicationId::from_uuid(row.application_id),
            job_id: job.id,
            candidate_id: row.candidate_id,
            candidate_name: candidate.full_name.clone(),
            job_opening_id: row.job_opening_id,
            status,
            revision: row.revision,
            contract_type: row.contract_type,
            contract_type_label,
            start_date: row.start_date,
            currency: row.currency,
            base_salary_cents: row.base_salary_cents,
            salary_period: row.salary_period,
            sign_on_bonus_cents: row.sign_on_bonus_cents,
            variable_pay_target_cents: row.variable_pay_target_cents,
            additional_terms: row.additional_terms,
            letter_body: row.letter_body,
            rendered_letter: row.rendered_letter,
            letter_sha256: row.letter_sha256.map(hex::encode),
            pay_findings: findings,
            approvers,
            approvals_history: history,
            submitted_by: row.submitted_by.map(|by| by.0),
            submitted_at: timestamp(row.submitted_at),
            recipient,
            approved_at: timestamp(row.approved_at),
            expires_in_days: row.expires_in_days,
            sent_at: timestamp(row.sent_at),
            expires_at: timestamp(row.expires_at),
            link_delivery: row.link_delivery.as_deref().and_then(LinkDelivery::parse),
            deliveries: deliveries
                .iter()
                .filter(|delivery| delivery.offer_id == row.id)
                .map(repository::DeliveryRow::delivery)
                .collect::<Result<_, _>>()?,
            created_by: row.created_by.0,
            created_at: from_micros(row.created_at),
            updated_at: from_micros(row.updated_at),
        });
    }
    Ok(views)
}

/// One offer of `unit`.
pub async fn view(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    id: JobOfferId,
) -> Result<OfferView, OfferError> {
    let row = repository::get(tx, unit, id, false)
        .await?
        .ok_or(OfferError::NotFound)?;
    assemble(tx, keys, vec![row])
        .await?
        .pop()
        .ok_or(OfferError::NotFound)
}

/// The offers of an application, newest first.
pub async fn views_for_application(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    application: ApplicationId,
) -> Result<Vec<OfferView>, OfferError> {
    repository::application(tx, unit, application, false)
        .await?
        .ok_or(OfferError::NotFound)?;
    let rows = repository::for_application(tx, unit, application).await?;
    assemble(tx, keys, rows).await
}

/// Where a page starts after: the last offer's update time and ID.
pub fn parse_cursor(cursor: &str) -> Option<(i64, Uuid)> {
    let text = String::from_utf8(URL_SAFE_NO_PAD.decode(cursor).ok()?).ok()?;
    let (at, id) = text.split_once('.')?;
    // No update is older than 1970, and PostgreSQL holds every time from there that this
    // type does.
    let at: i64 = at.parse().ok()?;
    (at >= 0 && Timestamp::from_microsecond(at).is_ok()).then_some((at, id.parse().ok()?))
}

fn page_of(mut rows: Vec<Row>, limit: usize) -> (Vec<Row>, Option<String>) {
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = rows
        .last()
        .filter(|_| more)
        .map(|row| URL_SAFE_NO_PAD.encode(format!("{}.{}", row.updated_at, row.id)));
    (rows, next)
}

/// The offers of `unit`, most recently updated first.
pub async fn list(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    status: Option<OfferStatus>,
    job: Option<JobId>,
    after: Option<(i64, Uuid)>,
    limit: usize,
) -> Result<OfferPage, OfferError> {
    let fetch = i64::try_from(limit + 1).unwrap_or(i64::MAX);
    let rows = repository::list(tx, unit, status, job, after, fetch).await?;
    let (rows, next_cursor) = page_of(rows, limit);
    Ok(OfferPage {
        items: assemble(tx, keys, rows).await?,
        next_cursor,
    })
}

/// The offers waiting for `user`'s decision in `units` (every unit when `None`). The caller passes
/// the units where the user holds `offers.approve` now.
pub async fn pending_for(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    user: UserId,
    units: Option<Vec<BusinessUnitId>>,
    after: Option<(i64, Uuid)>,
    limit: usize,
) -> Result<OfferPage, OfferError> {
    let fetch = i64::try_from(limit + 1).unwrap_or(i64::MAX);
    let units = units.map(|units| units.iter().map(|unit| unit.as_uuid()).collect());
    let rows = repository::pending_for(tx, user, units, after, fetch).await?;
    let (rows, next_cursor) = page_of(rows, limit);
    Ok(OfferPage {
        items: assemble(tx, keys, rows).await?,
        next_cursor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RANGE: Option<(i64, i64, SalaryPeriod)> = Some((1_000, 2_000, SalaryPeriod::Year));

    fn codes(
        range: Option<(i64, i64, SalaryPeriod)>,
        currency: &str,
        base: i64,
        period: &str,
    ) -> Vec<&'static str> {
        pay_findings("USD", range, Some(currency), Some(base), Some(period))
            .into_iter()
            .map(PayFinding::code)
            .collect()
    }

    #[test]
    fn a_base_salary_outside_the_job_range_is_reported() {
        for base in [999, 2_001] {
            assert_eq!(
                codes(RANGE, "USD", base, "year"),
                ["offer.pay.outside_job_range"]
            );
        }
        for base in [1_000, 2_000] {
            assert!(codes(RANGE, "USD", base, "year").is_empty());
        }
    }

    #[test]
    fn another_currency_is_reported_and_not_compared() {
        assert_eq!(
            codes(RANGE, "BRL", 1, "month"),
            ["offer.pay.currency_differs"]
        );
    }

    #[test]
    fn another_period_is_reported_and_not_compared() {
        assert_eq!(
            codes(RANGE, "USD", 1, "month"),
            ["offer.pay.period_differs"]
        );
    }

    #[test]
    fn a_job_without_a_range_is_reported() {
        assert_eq!(
            codes(None, "USD", 1, "year"),
            ["offer.pay.job_has_no_range"]
        );
    }
}
