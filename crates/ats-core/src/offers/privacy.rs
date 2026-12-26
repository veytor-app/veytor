//! The offers' candidate data (spec §7.13): export and erasure.

use serde_json::{Map, Value, json};

use crate::ids::JobOfferId;
use crate::privacy::ExportAudience;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError, Recipient,
};
use crate::repo;
use crate::storage::{BoxFuture, ObjectKey};
use crate::tenancy::TenantTx;

use super::{SHARED_PROVENANCE, repository};

pub(crate) struct Offers;

pub(crate) static PROVIDER: Offers = Offers;

fn note(locale: &str) -> &'static str {
    match locale {
        "pt-BR" => include_str!("../country_packs/generic/offers/export.pt-BR.txt"),
        _ => include_str!("../country_packs/generic/offers/export.en-US.txt"),
    }
    .trim_end()
}

/// Lists the offers that were sent to the address the candidate has now. Without a recipient
/// nothing can be shown to match, so nothing is listed. An answer follows its own provenance:
/// the share grant when one is named, else the address.
async fn section(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    recipient: Option<Recipient<'_>>,
) -> Result<ExportSection, PrivacyError> {
    let rows = repository::for_candidate(
        tx,
        candidate.business_unit_id,
        candidate.candidate_id,
        false,
    )
    .await?;
    let ids: Vec<_> = rows.iter().map(|row| row.id).collect();
    let answers = repository::answers(tx, &ids).await?;
    let mut offers = Vec::new();
    let mut withheld = false;
    let binding = recipient.map(|recipient| recipient.binding);
    let answered_by = recipient.and_then(|recipient| match recipient.share_grant {
        Some(grant) => Some(format!("{SHARED_PROVENANCE}{grant}")),
        None => binding.map(str::to_owned),
    });
    // An offer is listed only once it was sent: what never reached the candidate can still change.
    for row in rows.iter().filter(|row| row.sent_at.is_some()) {
        if binding.is_none() || row.provenance_email_sha256.as_deref() != binding {
            withheld = true;
            continue;
        }
        // The answer and its evidence follow their own provenance: without it the offer
        // reads as unanswered.
        let answer = answers.iter().find(|answer| answer.id == row.id);
        let shown = answer
            .filter(|answer| answered_by.is_some() && answer.answered_email_sha256 == answered_by);
        withheld |= answer.is_some() && shown.is_none();
        offers.push(json!({
            "answer": shown.map(answer_json),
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

/// The answer with its signature evidence, as the candidate made it.
fn answer_json(answer: &repository::AnswerRow) -> Value {
    json!({
        "status": answer.status,
        "answered_at": repository::timestamp(Some(answer.answered_at)).map(|at| at.to_string()),
        "signature_name": answer.signature_name,
        "signature_ip": answer.signature_ip,
        "signature_user_agent": answer.signature_user_agent,
        "signed_letter_sha256": answer.signed_letter_sha256.as_deref().map(hex::encode),
        "disclosure": answer.signed_disclosure_sha256.as_deref().map(|sha256| json!({
            "pack": answer.signed_disclosure_pack,
            "version": answer.signed_disclosure_version,
            "locale": answer.signed_disclosure_locale,
            "sha256": hex::encode(sha256),
        })),
        "link_delivery": answer.link_delivery,
        "answer_proof": answer.answer_proof,
        "decline_reason": answer.decline_reason,
        "decline_note": answer.decline_note,
    })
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
        recipient: Recipient<'a>,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(section(tx, candidate, Some(recipient)))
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
