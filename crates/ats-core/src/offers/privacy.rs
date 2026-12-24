//! The offers' candidate data (spec §7.13): export and erasure.

use serde_json::{Map, Value, json};

use crate::ids::JobOfferId;
use crate::privacy::ExportAudience;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo;
use crate::storage::{BoxFuture, ObjectKey};
use crate::tenancy::TenantTx;

use super::repository;

pub(crate) struct Offers;

pub(crate) static PROVIDER: Offers = Offers;

fn note(locale: &str) -> &'static str {
    match locale {
        "pt-BR" => include_str!("../country_packs/generic/offers/export.pt-BR.txt"),
        _ => include_str!("../country_packs/generic/offers/export.en-US.txt"),
    }
    .trim_end()
}

/// Lists the offers that were sent to the address the candidate has now, whose digest is
/// `binding`. Without a binding nothing can be shown to match, so nothing is listed.
async fn section(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    binding: Option<&str>,
) -> Result<ExportSection, PrivacyError> {
    let rows = repository::for_candidate(
        tx,
        candidate.business_unit_id,
        candidate.candidate_id,
        false,
    )
    .await?;
    let mut offers = Vec::new();
    let mut withheld = false;
    // An offer is listed only once it was sent: what never reached the candidate can still change.
    for row in rows.iter().filter(|row| row.sent_at.is_some()) {
        if binding.is_none() || row.provenance_email_sha256.as_deref() != binding {
            withheld = true;
            continue;
        }
        offers.push(json!({
            "letter": row.rendered_letter,
            "terms": row.terms_snapshot.as_ref().map(|terms| &terms.0),
            "sent_at": repository::timestamp(row.sent_at).map(|at| at.to_string()),
        }));
    }
    let mut section = Map::from_iter([("offers".to_owned(), Value::Array(offers))]);
    if withheld {
        let locale = repo::candidates::get(tx, candidate.business_unit_id, candidate.candidate_id)
            .await?
            .ok_or(PrivacyError::NotFound)?
            .locale;
        section.insert("offers_status".into(), json!("partial"));
        section.insert("offers_note".into(), json!(note(locale.as_str())));
    } else {
        section.insert("offers_status".into(), json!("complete"));
    }
    Ok(section)
}

impl CandidateDataProvider for Offers {
    fn tables(&self) -> &'static [&'static str] {
        &[
            "job_offers",
            "offer_approvals",
            "offer_emails",
            "link_share_grants",
        ]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(section(tx, candidate, None))
    }

    fn export_bound<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        _current: &'a CurrentKeys,
        binding: &'a str,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(section(tx, candidate, Some(binding)))
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            let unit = candidate.business_unit_id;
            let rows = repository::for_candidate(tx, unit, candidate.candidate_id, true).await?;
            for row in &rows {
                let status = row.status()?;
                if !matches!(
                    status,
                    super::OfferStatus::Draft
                        | super::OfferStatus::PendingApprover
                        | super::OfferStatus::Approved
                        | super::OfferStatus::SentToCandidate
                ) {
                    continue;
                }
                repository::withdraw(tx, row, "candidate_erased", candidate.at).await?;
                repository::supersede(tx, row.id, candidate.at).await?;
                repo::audit_logs::append(
                    tx,
                    &NewAuditEntry {
                        business_unit_id: Some(unit),
                        actor: Actor::System,
                        subject: Subject::Candidate(candidate.candidate_id),
                        event: AuditEvent::OfferWithdrawn {
                            offer_id: JobOfferId::from_uuid(row.id),
                            reason: "candidate_erased",
                        },
                        trace_id: None,
                        occurred_at: candidate.at,
                    },
                )
                .await?;
            }
            repository::erase(tx, unit, candidate.candidate_id, candidate.at).await?;
            Ok(Vec::new())
        })
    }
}
