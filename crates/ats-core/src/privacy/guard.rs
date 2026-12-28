//! The consent guard (consent and privacy spec §7.2; ADR 0004 §1, §2).
//!
//! No candidate data reaches an LLM unless an active consent covered it when the call began, and
//! no AI result or audit row is stored unless the same consent is still active when it is
//! committed. [`require_active_consent`] is the check; the values it returns carry the decision to
//! the places that need it:
//!
//! - a [`ConsentProof`] is bound to the transaction that produced it. Reading candidate data for
//!   AI ([`crate::privacy::ai_inputs`]) and storing a result ([`crate::privacy::ai_audit::append`])
//!   take one and refuse a proof of another transaction
//!   ([`ConsentError::ProofFromAnotherTransaction`]), so a proof never outlives its transaction;
//! - a [`ConsentTicket`] ([`ConsentProof::ticket`]) is an owned copy of the same identity for the
//!   time between two transactions. It authorizes the gateway call
//!   ([`crate::ai::LlmGateway::complete_for_candidate`]) and nothing else: no function that writes
//!   takes one.
//!
//! **Active** means: the latest ledger row of the (candidate, purpose) pair is a grant, it has not
//! expired on the caller's clock, its notice version is at least the effective minimum
//! ([`effective_min_notice_version`]: the greater of the `consent_notice_minimums` row of the
//! unit's country and this process's Country Pack, ADR 0012 section 5), the candidate is not
//! anonymized, and no erasure of theirs is `scheduled` behind a legal hold (spec §7.6). The guard
//! locks the candidate's row `FOR SHARE` first (ADR 0004 §1): consent writers and erasure take it
//! `FOR UPDATE`, so a withdrawal waits for a commit that holds a proof, and the commit waits for
//! a withdrawal in flight.

use std::collections::HashMap;
use std::fmt;

use jiff::Timestamp;
use uuid::Uuid;

use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, ConsentId, OrganizationId};
use crate::privacy::consents::{ConsentRecord, ConsentState};
use crate::privacy::notice_minimums::{
    effective_min_notice_version, effective_min_notice_versions,
};
use crate::repo;
use crate::tenancy::TenantTx;

/// Why the guard refused. Carries no personal data.
#[derive(Debug, thiserror::Error)]
pub enum ConsentError {
    /// The candidate has not actively consented to `purpose` (an API answers `409
    /// consent-required` with the purpose; a job records `ai.skipped_no_consent` and completes).
    #[error("no active consent for {purpose}")]
    NoActiveConsent { purpose: Purpose },
    #[error("the candidate is anonymized")]
    CandidateAnonymized,
    /// No such candidate in the business unit of the transaction's organization.
    #[error("the candidate does not exist")]
    NotFound,
    /// The proof was produced in another transaction.
    #[error("the consent proof belongs to another transaction")]
    ProofFromAnotherTransaction,
    #[error(transparent)]
    Database(#[from] DbError),
}

/// Who and what a consent decision is about: the same in a proof and in its ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Identity {
    organization_id: OrganizationId,
    business_unit_id: BusinessUnitId,
    candidate_id: CandidateId,
    purpose: Purpose,
    consent_id: ConsentId,
}

/// Proof, inside one transaction, that the candidate actively consents to a purpose.
///
/// Only [`require_active_consent`] creates one. It is neither `Clone` nor `Copy`, and every
/// function that takes one refuses it in another transaction.
pub struct ConsentProof {
    identity: Identity,
    transaction: Uuid,
}

impl fmt::Debug for ConsentProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConsentProof")
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl ConsentProof {
    pub fn organization_id(&self) -> OrganizationId {
        self.identity.organization_id
    }

    pub fn business_unit_id(&self) -> BusinessUnitId {
        self.identity.business_unit_id
    }

    pub fn candidate_id(&self) -> CandidateId {
        self.identity.candidate_id
    }

    pub fn purpose(&self) -> Purpose {
        self.identity.purpose
    }

    /// The `granted` ledger row that is the active consent.
    pub fn consent_id(&self) -> ConsentId {
        self.identity.consent_id
    }

    /// An owned copy of this proof's identity, for the gateway call between two transactions.
    pub fn ticket(&self) -> ConsentTicket {
        ConsentTicket {
            identity: self.identity,
        }
    }

    /// `Ok` when this proof was produced in `tx`.
    pub(crate) fn check(&self, tx: &TenantTx) -> Result<(), ConsentError> {
        if tx.identity() == self.transaction && tx.organization_id() == self.organization_id() {
            Ok(())
        } else {
            Err(ConsentError::ProofFromAnotherTransaction)
        }
    }

    /// Whether `ticket` names the same organization, unit, candidate, purpose, and consent.
    pub fn matches(&self, ticket: &ConsentTicket) -> bool {
        self.identity == ticket.identity
    }
}

/// The identity of a [`ConsentProof`], carried between the transaction that read the inputs and
/// the one that commits the result. It authorizes the AI call only, never a database write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentTicket {
    identity: Identity,
}

impl ConsentTicket {
    pub fn organization_id(&self) -> OrganizationId {
        self.identity.organization_id
    }

    pub fn business_unit_id(&self) -> BusinessUnitId {
        self.identity.business_unit_id
    }

    pub fn candidate_id(&self) -> CandidateId {
        self.identity.candidate_id
    }

    pub fn purpose(&self) -> Purpose {
        self.identity.purpose
    }

    pub fn consent_id(&self) -> ConsentId {
        self.identity.consent_id
    }
}

/// Checks that the candidate of `unit` actively consents to `purpose` at `now` (the injectable
/// clock's time), after locking the candidate's row `FOR SHARE`. Every AI operation calls it
/// first, in the transaction that reads its inputs, and again in the one that commits its result.
pub async fn require_active_consent(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    purpose: Purpose,
    now: Timestamp,
) -> Result<ConsentProof, ConsentError> {
    require_active_consent_at(tx, unit, candidate, purpose, &|| now).await
}

/// [`require_active_consent`] with the clock read after every lock and read of the check is
/// done, immediately before the decision. A grant that expires while the check waits for the
/// candidate's row therefore refuses (ADR 0004 §2, expiry is judged at the end).
pub(crate) async fn require_active_consent_at(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    purpose: Purpose,
    clock: &(dyn Fn() -> Timestamp + Sync),
) -> Result<ConsentProof, ConsentError> {
    let locked = repo::ai_audit::lock_candidate(tx, unit, candidate)
        .await?
        .ok_or(ConsentError::NotFound)?;
    if locked.anonymized {
        return Err(ConsentError::CandidateAnonymized);
    }
    // Under a legal hold the erasure waits, and no AI processing happens meanwhile (spec §7.6):
    // a scheduled erasure counts as no consent, whatever the ledger says.
    if repo::privacy_requests::erasure_scheduled(tx, unit, candidate).await? {
        return Err(ConsentError::NoActiveConsent { purpose });
    }
    let min_version = effective_min_notice_version(tx, unit, purpose).await?;
    let latest = repo::privacy_consents::latest(tx, unit, candidate, purpose).await?;
    decide(tx, unit, candidate, purpose, latest, clock(), min_version)
        .ok_or(ConsentError::NoActiveConsent { purpose })
}

/// The decision of the guard over the latest ledger row of a locked candidate who is neither
/// anonymized nor about to be erased: the one definition of both forms of the check.
fn decide(
    tx: &TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    purpose: Purpose,
    latest: Option<ConsentRecord>,
    now: Timestamp,
    min_version: u32,
) -> Option<ConsentProof> {
    let state = ConsentState::of(latest.as_ref(), now, min_version, false);
    let grant = latest.filter(|_| state.is_active())?;
    Some(ConsentProof {
        identity: Identity {
            organization_id: tx.organization_id(),
            business_unit_id: unit,
            candidate_id: candidate,
            purpose,
            consent_id: grant.id,
        },
        transaction: tx.identity(),
    })
}

/// The grant of each of `purposes` that is active for each of `candidates` at `now`, read without
/// locking anything. It is **not** a proof and admits no AI operation: it answers a caller that
/// must not wait on a candidate's row, or that already holds it. A candidate under a legal hold
/// has no active grant.
pub async fn active_grants(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidates: &[CandidateId],
    purposes: &[Purpose],
    now: Timestamp,
) -> Result<HashMap<CandidateId, Vec<Option<ConsentId>>>, DbError> {
    let scheduled = repo::privacy_requests::erasures_scheduled(tx, unit, candidates).await?;
    let min_versions = effective_min_notice_versions(tx, unit, purposes).await?;
    let latest: HashMap<(CandidateId, Purpose), ConsentRecord> =
        repo::privacy_consents::latest_per_purpose(tx, unit, candidates)
            .await?
            .into_iter()
            .map(|record| ((record.candidate_id, record.purpose), record))
            .collect();
    Ok(candidates
        .iter()
        .map(|candidate| {
            let grants = purposes
                .iter()
                .zip(&min_versions)
                .map(|(purpose, min_version)| {
                    if scheduled.contains(candidate) {
                        return None;
                    }
                    let row = latest.get(&(*candidate, *purpose)).cloned();
                    decide(tx, unit, *candidate, *purpose, row, now, *min_version)
                        .map(|proof| proof.consent_id())
                })
                .collect();
            (*candidate, grants)
        })
        .collect())
}

/// [`require_active_consent`] of every purpose of `purposes` for many candidates of `unit`, in a
/// fixed number of statements (ADR 0012 section 5). It locks the candidates' rows `FOR SHARE` in
/// ascending ID order, in one statement. A candidate is in the answer, with one proof per purpose
/// in the order given, only when every purpose is active.
pub async fn require_active_consents_many(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidates: &[CandidateId],
    purposes: &[Purpose],
    now: Timestamp,
) -> Result<HashMap<CandidateId, Vec<ConsentProof>>, DbError> {
    let present = repo::ai_audit::lock_candidates(tx, unit, candidates).await?;
    let scheduled = repo::privacy_requests::erasures_scheduled(tx, unit, candidates).await?;
    let min_versions = effective_min_notice_versions(tx, unit, purposes).await?;
    let latest: HashMap<(CandidateId, Purpose), ConsentRecord> =
        repo::privacy_consents::latest_per_purpose(tx, unit, candidates)
            .await?
            .into_iter()
            .map(|record| ((record.candidate_id, record.purpose), record))
            .collect();
    Ok(present
        .into_iter()
        .filter(|candidate| !scheduled.contains(candidate))
        .filter_map(|candidate| {
            let proofs = purposes
                .iter()
                .zip(&min_versions)
                .map(|(purpose, min_version)| {
                    let row = latest.get(&(candidate, *purpose)).cloned();
                    decide(tx, unit, candidate, *purpose, row, now, *min_version)
                })
                .collect::<Option<Vec<_>>>()?;
            Some((candidate, proofs))
        })
        .collect())
}
