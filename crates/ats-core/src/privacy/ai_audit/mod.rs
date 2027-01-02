//! The hash-chained AI audit log (consent and privacy spec §5.4, §5.4.1, §7.2, §7.7; ADR 0004
//! §2, §4, §5).
//!
//! One row per AI operation on a candidate's data, written in the transaction that stores its
//! result. The row ([`chain::ChainRow`], `ai_scoring_audit_logs`, append-only) holds no personal
//! data; the evaluation, which quotes the candidate, is its payload (`ai_audit_payloads`), which
//! erasure deletes. Each organization has one chain: every append locks the head, links to it, and
//! moves it forward, so appends of one organization queue for a few milliseconds and other
//! organizations never wait.
//!
//! **The three steps of an AI operation** (spec §7.2), never one transaction around the call:
//!
//! 1. a transaction runs [`crate::privacy::guard::require_active_consent`], reads the inputs with
//!    the proof ([`crate::privacy::ai_inputs`]), takes a ticket, and commits;
//! 2. [`crate::ai::LlmGateway::complete_for_candidate`] runs with the ticket, outside any
//!    transaction;
//! 3. a new transaction runs [`commit`]: the guard again, then either [`append`] when the active
//!    consent is still the ticket's, or a discard (`ai.discarded_consent_changed`, nothing else
//!    stored) when it changed during the call.
//!
//! A job the guard refuses at step 1 calls [`record_skip`] (`ai.skipped_no_consent`) and
//! completes without calling the gateway and without a retry.
//!
//! **What `input_digest` is, and is not (decision B3).** `HMAC-SHA-256(salt, canonical inputs)`
//! under the payload's salt. The inputs are never stored, so nobody can recompute it from
//! Veytor's data and it is not proof of what was sent: [`verify`] only hashes its bytes as part
//! of the row. Its only use is comparison ([`compare_inputs`]): while the salt exists, someone who
//! holds a copy of the claimed inputs can check whether they match.

pub mod chain;

use std::time::Duration;

use jiff::Timestamp;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

pub use chain::{
    BrokenReason, CHAIN_VERSION, ChainHead, ChainReport, ChainRow, canonical_inputs, keyed_digest,
};

use crate::ai::clock;
use crate::ai::{CandidateCompletion, CandidateEmbeddings, ProviderKind};
use crate::auth::password_reset::{WINDOW, take_window, window_start};
use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::ids::{AiAuditEntryId, BusinessUnitId, CandidateId, ConsentId, OrganizationId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::privacy::guard::{ConsentError, ConsentProof, require_active_consent};
use crate::repo;
use crate::tenancy::TenantTx;

/// The criteria and weights an evaluation used. They describe the job, not the person. Stored as
/// the exact JSON bytes that were hashed and read back leniently (REL-02).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Weights {
    #[serde(default)]
    pub criteria: Vec<WeightedCriterion>,
    /// The match settings of a score (ADR 0016 A6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<ScoreComponents>,
    /// The talent pool's ranking settings (ADR 0012 section 6): `{}` on a profile embedding's
    /// row, the kind and `RRF_K` on a search's: constants, so they link no entry to one search.
    /// A rediscovery run's also holds the filter derived from its job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub talent_search: Option<TalentSearchWeights>,
}

/// The `talent_search` member of [`Weights`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TalentSearchWeights {
    /// `None` on a profile embedding's row, or when a later build stored a kind unknown here.
    #[serde(
        default,
        deserialize_with = "known_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub kind: Option<TalentSearchKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rrf_k: Option<u32>,
    /// The filter a rediscovery run derived from its job. Job-side data: no candidate's own
    /// export holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<crate::talent::rediscovery::RunFilter>,
}

/// How a talent search was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TalentSearchKind {
    Structured,
    Natural,
    Rediscovery,
}

impl TalentSearchKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Structured => "structured",
            Self::Natural => "natural",
            Self::Rediscovery => "rediscovery",
        }
    }
}

/// An unknown value of a closed set reads as `None`, so it does not lose the other members
/// (REL-02).
fn known_or_none<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// The numeric match settings a score was computed under (resume parsing spec §6.6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoreComponents {
    #[serde(default)]
    pub overall_skill: u32,
    #[serde(default)]
    pub recent_skill: u32,
    #[serde(default)]
    pub seniority: u32,
    #[serde(default)]
    pub recency_window_months: u32,
    /// The minimum years of the seniority level, `None` when no level is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seniority_min_years: Option<u32>,
}

/// One criterion and its relative weight.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeightedCriterion {
    /// Recorded in place of the name by `fit.score` and `fit.explain`, which keep recruiter text
    /// out of the chain (resume parsing spec §4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion_id: Option<uuid::Uuid>,
    /// Empty, and not stored, on a row that records the criterion by ID.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default)]
    pub weight: u32,
}

impl Weights {
    /// The stored bytes: compact JSON.
    pub fn to_stored(&self) -> String {
        serde_json::to_string(self).expect("weights serialize")
    }

    /// The weights `stored` holds; unknown or missing fields fall back to their defaults.
    pub fn from_stored(stored: &str) -> Self {
        serde_json::from_str(stored).unwrap_or_default()
    }

    /// What a candidate's own export shows of these weights (talent pool search spec §7.7). The
    /// talent member is rebuilt field by field, so a member added to it fails the build until it
    /// is classified as candidate-safe or not.
    #[must_use]
    pub fn candidate_view(&self) -> Self {
        Self {
            criteria: self.criteria.clone(),
            components: self.components,
            talent_search: self.talent_search.as_ref().map(
                |TalentSearchWeights {
                     kind,
                     rrf_k,
                     filter: _,
                 }| TalentSearchWeights {
                    kind: *kind,
                    rrf_k: *rrf_k,
                    filter: None,
                },
            ),
        }
    }
}

/// What a feature stores for one evaluation, with the completion that produced it.
#[derive(Debug)]
pub struct NewAiAuditEntry<'a, T> {
    pub completion: &'a CandidateCompletion<T>,
    /// The feature's stable name, such as `resume.score`.
    pub feature: &'static str,
    /// The version of the trusted instructions.
    pub prompt_version: &'static str,
    pub weights: &'a Weights,
    /// The evaluation: per-criterion scores and the citations that back them. Personal data;
    /// stored only in the payload.
    pub outcome: &'a serde_json::Value,
}

/// Why an entry could not be appended.
#[derive(Debug, thiserror::Error)]
pub enum AppendError {
    #[error("the consent proof belongs to another transaction")]
    ProofFromAnotherTransaction,
    /// The completion was made under another consent, candidate, or organization than the proof.
    #[error("the completion was not made under this consent")]
    NotThisConsent,
    /// `append_score` writes `resume_parse_id` into the outcome, so the outcome must be an object
    /// without that key.
    #[error("the score outcome must be an object without `resume_parse_id`")]
    UnusableScoreOutcome,
    /// A score records its criteria by ID: a name is recruiter text (spec §4).
    #[error("the score weights must not name a criterion")]
    NamedScoreCriterion,
    #[error(transparent)]
    Database(#[from] DbError),
}

/// 32 random bytes from the operating system.
fn random_salt() -> [u8; 32] {
    use ring::rand::SecureRandom as _;
    let mut salt = [0u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut salt)
        .expect("the operating system's random source");
    salt
}

/// Stores the evaluation and appends its chained row, under `proof`, which must come from `tx`
/// and be the consent the completion was made under. Links the row to the organization's head
/// and moves the head, in `tx`. Returns the entry's ID.
pub async fn append<T>(
    tx: &mut TenantTx,
    proof: &ConsentProof,
    entry: NewAiAuditEntry<'_, T>,
    now: Timestamp,
) -> Result<AiAuditEntryId, AppendError> {
    proof
        .check(tx)
        .map_err(|_| AppendError::ProofFromAnotherTransaction)?;
    if !proof.matches(&entry.completion.ticket) {
        return Err(AppendError::NotThisConsent);
    }
    let completion = entry.completion;
    let parts = RowParts {
        feature: entry.feature,
        llm_purpose: completion.llm_purpose,
        provider: completion.provider.as_str(),
        model: &completion.model,
        prompt_version: entry.prompt_version,
        weights: entry.weights,
        inputs: &completion.inputs.0,
        usage_record_id: Some(completion.usage_record_id),
        request_id: &completion.request_id,
        outcome: entry.outcome,
    };
    let id = AiAuditEntryId::new();
    append_row(tx, id, proof, parts, now).await?;
    Ok(id)
}

/// Where the embeddings of a score came from (ADR 0016 A6).
#[derive(Debug, Clone, Copy)]
pub enum ScoreEmbeddings<'a> {
    /// This evaluation sent candidate data to the provider: the row records that call.
    Sent(&'a CandidateEmbeddings),
    /// Every candidate vector was already stored (a re-score, or another application of the same
    /// candidate): no candidate request and no usage record. The provider and model are those
    /// stored with the vectors used.
    Stored {
        provider: ProviderKind,
        model: &'a str,
        /// What the score was computed from, label and text, for the input digest.
        inputs: &'a [(&'a str, &'a str)],
        request_id: &'a str,
    },
}

/// A score to record. It is the only entry that can lack a usage record.
#[derive(Debug)]
pub struct NewScoreEntry<'a> {
    pub embeddings: ScoreEmbeddings<'a>,
    pub prompt_version: &'static str,
    /// Criterion IDs, weights, and match settings only: no recruiter text.
    pub weights: &'a Weights,
    /// The parse the score was computed from. A score from stored embeddings has no
    /// finalization row, so the payload is its only lasting link to the parse. It is erased
    /// with the payload, which the chained digest covers until then.
    pub resume_parse_id: uuid::Uuid,
    /// An object without a `resume_parse_id` key: `append_score` adds it.
    pub outcome: &'a serde_json::Value,
}

/// [`append`] for a `fit.score`. A call this evaluation made must have been made under
/// `proof`'s consent.
pub async fn append_score(
    tx: &mut TenantTx,
    proof: &ConsentProof,
    entry: NewScoreEntry<'_>,
    now: Timestamp,
) -> Result<AiAuditEntryId, AppendError> {
    let id = AiAuditEntryId::new();
    append_score_as(tx, id, proof, entry, now).await?;
    Ok(id)
}

/// [`append_score`] under an ID the caller chose, and already stored in what the row records.
pub(crate) async fn append_score_as(
    tx: &mut TenantTx,
    id: AiAuditEntryId,
    proof: &ConsentProof,
    entry: NewScoreEntry<'_>,
    now: Timestamp,
) -> Result<(), AppendError> {
    proof
        .check(tx)
        .map_err(|_| AppendError::ProofFromAnotherTransaction)?;
    if entry.weights.criteria.iter().any(|c| !c.name.is_empty()) {
        return Err(AppendError::NamedScoreCriterion);
    }
    let mut outcome = entry.outcome.clone();
    match outcome.as_object_mut() {
        Some(fields) if !fields.contains_key("resume_parse_id") => fields.insert(
            "resume_parse_id".to_owned(),
            entry.resume_parse_id.to_string().into(),
        ),
        _ => return Err(AppendError::UnusableScoreOutcome),
    };
    let canonical;
    let (llm_purpose, provider, model, inputs, usage_record_id, request_id) = match entry.embeddings
    {
        ScoreEmbeddings::Sent(sent) => {
            if !proof.matches(&sent.ticket) {
                return Err(AppendError::NotThisConsent);
            }
            (
                sent.llm_purpose,
                sent.embeddings.provider.as_str(),
                sent.embeddings.model.as_str(),
                &sent.inputs.0,
                Some(sent.usage_record_id),
                sent.request_id.as_str(),
            )
        }
        ScoreEmbeddings::Stored {
            provider,
            model,
            inputs,
            request_id,
        } => {
            canonical = canonical_inputs(inputs.iter().copied());
            (
                "fit.embed",
                provider.as_str(),
                model,
                &canonical,
                None,
                request_id,
            )
        }
    };
    let parts = RowParts {
        feature: "fit.score",
        llm_purpose,
        provider,
        model,
        prompt_version: entry.prompt_version,
        weights: entry.weights,
        inputs,
        usage_record_id,
        request_id,
        outcome: &outcome,
    };
    Ok(append_row(tx, id, proof, parts, now).await?)
}

/// The feature of a talent pool embedding's row.
pub const TALENT_PROFILE_FEATURE: &str = "talent.profile";
/// An embedding has no prompt; the row names the version of the talent pool feature (ADR 0012
/// section 6).
const TALENT_PROMPT_VERSION: &str = "talent-v1";

/// [`append`] for a talent pool embedding (talent pool search spec §6.1 step 2): the row holds no
/// weight, and its payload names the embedded text by digest only.
pub async fn append_profile_embedding(
    tx: &mut TenantTx,
    proof: &ConsentProof,
    sent: &CandidateEmbeddings,
    text_digest: &[u8; 32],
    now: Timestamp,
) -> Result<AiAuditEntryId, AppendError> {
    proof
        .check(tx)
        .map_err(|_| AppendError::ProofFromAnotherTransaction)?;
    if !proof.matches(&sent.ticket) {
        return Err(AppendError::NotThisConsent);
    }
    let outcome = serde_json::json!({
        "text_digest": crate::talent::jobs::text_digest_hex(text_digest),
        "model": sent.embeddings.model,
        "dimensions": sent.embeddings.dimensions,
    });
    let parts = RowParts {
        feature: TALENT_PROFILE_FEATURE,
        llm_purpose: sent.llm_purpose,
        provider: sent.embeddings.provider.as_str(),
        model: &sent.embeddings.model,
        prompt_version: TALENT_PROMPT_VERSION,
        weights: &Weights {
            talent_search: Some(TalentSearchWeights::default()),
            ..Weights::default()
        },
        inputs: &sent.inputs.0,
        usage_record_id: Some(sent.usage_record_id),
        request_id: &sent.request_id,
        outcome: &outcome,
    };
    let id = AiAuditEntryId::new();
    append_row(tx, id, proof, parts, now).await?;
    Ok(id)
}

/// What a row records besides its consent and its place in the chain.
struct RowParts<'a> {
    feature: &'static str,
    llm_purpose: &'static str,
    provider: &'a str,
    model: &'a str,
    prompt_version: &'static str,
    weights: &'a Weights,
    inputs: &'a [u8],
    usage_record_id: Option<uuid::Uuid>,
    request_id: &'a str,
    outcome: &'a serde_json::Value,
}

async fn append_row(
    tx: &mut TenantTx,
    id: AiAuditEntryId,
    proof: &ConsentProof,
    entry: RowParts<'_>,
    now: Timestamp,
) -> Result<(), DbError> {
    let head = repo::ai_audit::lock_head(tx).await?;
    let linked = link(head, id, proof, entry, now);
    repo::ai_audit::append(tx, &linked.row).await?;
    linked.insert_payload(tx, proof).await?;
    Ok(())
}

/// A row linked after a head, with the payload its digests cover.
struct Linked {
    row: ChainRow,
    outcome: String,
    salt: [u8; 32],
}

impl Linked {
    async fn insert_payload(
        &self,
        tx: &mut TenantTx,
        proof: &ConsentProof,
    ) -> Result<AiAuditEntryId, DbError> {
        let id = AiAuditEntryId::from_uuid(self.row.id);
        repo::ai_audit::insert_payload(
            tx,
            proof.business_unit_id(),
            proof.candidate_id(),
            id,
            &self.outcome,
            &self.salt,
        )
        .await?;
        Ok(id)
    }
}

/// The row that follows `head`, under `proof`.
fn link(
    head: ChainHead,
    id: AiAuditEntryId,
    proof: &ConsentProof,
    entry: RowParts<'_>,
    now: Timestamp,
) -> Linked {
    let salt = random_salt();
    let outcome = entry.outcome.to_string();
    let mut row = ChainRow {
        id: id.as_uuid(),
        organization_id: proof.organization_id().as_uuid(),
        business_unit_id: proof.business_unit_id().as_uuid(),
        candidate_id: proof.candidate_id().as_uuid(),
        purpose: proof.purpose().as_str().to_owned(),
        consent_id: proof.consent_id().as_uuid(),
        feature: entry.feature.to_owned(),
        llm_purpose: entry.llm_purpose.to_owned(),
        provider: entry.provider.to_owned(),
        model: entry.model.to_owned(),
        prompt_version: entry.prompt_version.to_owned(),
        weights: entry.weights.to_stored(),
        input_digest: keyed_digest(&salt, entry.inputs),
        payload_digest: keyed_digest(&salt, outcome.as_bytes()),
        usage_record_id: entry.usage_record_id,
        request_id: TraceId::parse(entry.request_id)
            .map(|id| id.as_str().to_owned())
            .unwrap_or_default(),
        occurred_at_micros: now.as_microsecond(),
        chain_version: CHAIN_VERSION,
        chain_seq: head.chain_seq + 1,
        prev_hash: head.row_hash,
        row_hash: [0; 32],
    };
    row.row_hash = row.compute_hash().expect("the current version encodes");
    Linked { row, outcome, salt }
}

/// The `provider` and `model` of a computed row when no embedding model ranked it.
const FULL_TEXT: (&str, &str) = ("veytor", "full-text");

/// A result the server computed from a candidate's stored data, with no provider call for it,
/// such as a place in a talent search's ranking (ADR 0012 section 6). Each row gets a request ID
/// of its own and no usage record, so no chained column links two candidates' rows.
#[derive(Debug, Clone, Copy)]
pub struct ComputedEntry<'a> {
    /// The feature's stable name, such as `talent.search`.
    pub feature: &'static str,
    pub llm_purpose: &'static str,
    /// The embedding model that took part in the computation, if one did.
    pub embedding: Option<(ProviderKind, &'a str)>,
    pub prompt_version: &'static str,
    pub weights: &'a Weights,
    /// What the result was computed from, label and text, for the input digest only.
    pub inputs: &'a [(&'a str, &'a str)],
    /// The result for this candidate. Personal data; stored only in the payload.
    pub outcome: &'a serde_json::Value,
}

/// [`append`] for a computed result, under `proof` of the candidate's `ai_scoring` consent.
pub async fn append_computed(
    tx: &mut TenantTx,
    proof: &ConsentProof,
    entry: ComputedEntry<'_>,
    now: Timestamp,
) -> Result<AiAuditEntryId, AppendError> {
    let ids = append_computed_many(tx, &[(proof, entry)], now).await?;
    Ok(ids[0])
}

/// [`append_computed`] for every entry of a page, in order, under one lock of the chain head,
/// which moves once. Every proof is checked before anything is locked or written. Returns the
/// entries' IDs in the order given.
pub async fn append_computed_many(
    tx: &mut TenantTx,
    entries: &[(&ConsentProof, ComputedEntry<'_>)],
    now: Timestamp,
) -> Result<Vec<AiAuditEntryId>, AppendError> {
    for (proof, _) in entries {
        proof
            .check(tx)
            .map_err(|_| AppendError::ProofFromAnotherTransaction)?;
        if proof.purpose() != Purpose::AiScoring {
            return Err(AppendError::NotThisConsent);
        }
    }
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    let mut head = repo::ai_audit::lock_head(tx).await?;
    let mut ids = Vec::with_capacity(entries.len());
    for (proof, entry) in entries {
        let (provider, model) = entry
            .embedding
            .map_or(FULL_TEXT, |(provider, model)| (provider.as_str(), model));
        let request_id = uuid::Uuid::new_v4().to_string();
        let parts = RowParts {
            feature: entry.feature,
            llm_purpose: entry.llm_purpose,
            provider,
            model,
            prompt_version: entry.prompt_version,
            weights: entry.weights,
            inputs: &canonical_inputs(entry.inputs.iter().copied()),
            usage_record_id: None,
            request_id: &request_id,
            outcome: entry.outcome,
        };
        let linked = link(head, AiAuditEntryId::new(), proof, parts, now);
        repo::ai_audit::insert_row(tx, &linked.row).await?;
        head = ChainHead {
            chain_seq: linked.row.chain_seq,
            row_hash: linked.row.row_hash,
        };
        ids.push(linked.insert_payload(tx, proof).await?);
    }
    repo::ai_audit::move_head(tx, head).await?;
    Ok(ids)
}

/// The outcome of step 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Committed {
    /// The consent was still the ticket's: the result and its audit row are stored.
    Stored(AiAuditEntryId),
    /// The consent changed during the call: nothing was stored, and
    /// `ai.discarded_consent_changed` was written.
    Discarded,
}

/// Why step 3 failed. Carries no personal data.
#[derive(Debug, thiserror::Error)]
pub enum CommitError {
    /// The candidate is gone from the unit.
    #[error("the candidate does not exist")]
    NotFound,
    #[error(transparent)]
    Database(#[from] DbError),
}

/// Step 3 of an AI operation, in a new transaction `tx` the caller commits: runs the guard
/// again and, when the active consent is still the one the completion was made under, appends
/// the entry. Otherwise (withdrawn, expired, granted again, or the candidate anonymized during
/// the call) it discards the result and writes `ai.discarded_consent_changed` with the purpose
/// and both consent IDs, by `actor`.
pub async fn commit<T>(
    tx: &mut TenantTx,
    entry: NewAiAuditEntry<'_, T>,
    actor: Actor,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<Committed, CommitError> {
    let ticket = entry.completion.ticket.clone();
    let guard = require_active_consent(
        tx,
        ticket.business_unit_id(),
        ticket.candidate_id(),
        ticket.purpose(),
        now,
    )
    .await;
    match guard {
        Ok(proof) if proof.matches(&ticket) => {
            let id = append(tx, &proof, entry, now)
                .await
                .map_err(|err| match err {
                    AppendError::Database(db) => CommitError::Database(db),
                    other => CommitError::Database(DbError::Query(Box::new(other))),
                })?;
            Ok(Committed::Stored(id))
        }
        Ok(_) | Err(ConsentError::NoActiveConsent { .. } | ConsentError::CandidateAnonymized) => {
            let latest = repo::privacy_consents::latest(
                tx,
                ticket.business_unit_id(),
                ticket.candidate_id(),
                ticket.purpose(),
            )
            .await?;
            repo::audit_logs::append(
                tx,
                &NewAuditEntry {
                    business_unit_id: Some(ticket.business_unit_id()),
                    actor,
                    subject: Subject::Candidate(ticket.candidate_id()),
                    event: AuditEvent::AiDiscardedConsentChanged {
                        purpose: ticket.purpose(),
                        feature: entry.feature,
                        consent_id: ticket.consent_id(),
                        latest_consent_id: latest.map(|row| row.id),
                        call: None,
                    },
                    trace_id,
                    occurred_at: now,
                },
            )
            .await?;
            Ok(Committed::Discarded)
        }
        Err(ConsentError::NotFound) => Err(CommitError::NotFound),
        Err(ConsentError::Database(db)) => Err(CommitError::Database(db)),
        Err(other @ ConsentError::ProofFromAnotherTransaction) => {
            Err(CommitError::Database(DbError::Query(Box::new(other))))
        }
    }
}

/// Records that `feature` skipped the candidate because the guard found no active consent for
/// `purpose` (`ai.skipped_no_consent`). A job calls it instead of the gateway, then completes.
#[allow(clippy::too_many_arguments)]
pub async fn record_skip(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    purpose: Purpose,
    feature: &'static str,
    actor: Actor,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor,
            subject: Subject::Candidate(candidate),
            event: AuditEvent::AiSkippedNoConsent { purpose, feature },
            trace_id,
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}

/// The rows verification reads per query.
const VERIFY_BATCH: i64 = 500;

/// Recomputes the transaction's organization's chain in `chain_seq` order, in batches, and
/// checks its end against the head (spec §7.7; ADR 0004 §4, §5). Reads nothing else and writes
/// nothing.
///
/// The head is read first, without a lock, and the chain is checked up to it, so appends never
/// wait and an append that commits during the run is left to the next one. A committed row
/// beyond that head is such an append only when the head has since moved past it (an append
/// moves both in one transaction); otherwise the head was moved back or removed, and the chain
/// is checked to its end against the head as it is now.
pub async fn verify(tx: &mut TenantTx) -> Result<ChainReport, DbError> {
    verify_pausing(tx, std::future::ready(())).await
}

/// [`verify`], awaiting `after_rows` once the rows up to the head were read, so a test can
/// commit an append at exactly that point.
async fn verify_pausing(
    tx: &mut TenantTx,
    after_rows: impl Future<Output = ()>,
) -> Result<ChainReport, DbError> {
    let head = repo::ai_audit::head(tx).await?;
    let bound = head.unwrap_or(ChainHead::EMPTY).chain_seq;
    let check = check_rows(tx, chain::ChainCheck::default(), bound).await?;
    after_rows.await;
    if let Some(beyond) = repo::ai_audit::first_seq_after(tx, bound).await? {
        let current = repo::ai_audit::head(tx).await?;
        if current.unwrap_or(ChainHead::EMPTY).chain_seq < beyond {
            let check = check_rows(tx, check, i64::MAX).await?;
            return Ok(check.finish(current));
        }
    }
    Ok(check.finish(head))
}

/// Continues `check` through the rows after its last one, up to `up_to_seq`.
async fn check_rows(
    tx: &mut TenantTx,
    mut check: chain::ChainCheck,
    up_to_seq: i64,
) -> Result<chain::ChainCheck, DbError> {
    loop {
        let batch =
            repo::ai_audit::chain_batch(tx, check.last_seq(), up_to_seq, VERIFY_BATCH).await?;
        let done = (batch.len() as i64) < VERIFY_BATCH;
        for (row, payload) in &batch {
            check.push(row, payload);
        }
        if done {
            return Ok(check);
        }
    }
}

/// [`verify`], then `ai_audit.chain_verified` with its outcome, by `actor`.
pub async fn verify_and_record(
    tx: &mut TenantTx,
    actor: Actor,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<ChainReport, DbError> {
    let report = verify(tx).await?;
    record_verification(tx, &report, actor, trace_id, now).await?;
    Ok(report)
}

/// [`verify_and_record`], awaiting `after_rows` once verification read the rows. Tests only.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub async fn verify_and_record_pausing(
    tx: &mut TenantTx,
    actor: Actor,
    trace_id: Option<TraceId>,
    now: Timestamp,
    after_rows: impl Future<Output = ()>,
) -> Result<ChainReport, DbError> {
    let report = verify_pausing(tx, after_rows).await?;
    record_verification(tx, &report, actor, trace_id, now).await?;
    Ok(report)
}

/// Appends `ai_audit.chain_verified` with `report`'s outcome.
async fn record_verification(
    tx: &mut TenantTx,
    report: &ChainReport,
    actor: Actor,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization = tx.organization_id();
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: None,
            actor,
            subject: Subject::Organization(organization),
            event: AuditEvent::AiAuditChainVerified {
                verified: report.verified,
                entries: report.entries,
                erased_entries: report.erased_entries,
                head_chain_seq: u64::try_from(report.head.chain_seq).unwrap_or_default(),
                broken_reason: report.broken_reason.map(BrokenReason::as_str),
                first_broken_entry_id: report.first_broken_entry_id.map(AiAuditEntryId::from_uuid),
            },
            trace_id,
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}

/// Verification runs per organization per window (decision B4).
pub const VERIFY_LIMIT: i32 = 5;

/// The verification counter's key of an organization, separate from every other limit's keys.
pub fn verify_counter_key(organization: OrganizationId) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"talvoro.ai-audit-verify.v1\0");
    hasher.update(organization.as_uuid().as_bytes());
    hasher.finalize().into()
}

/// The verification limit: [`VERIFY_LIMIT`] runs per organization per one-hour UTC window, in
/// the fixed-window counters of ADR 0003 §2, shared by every API process.
#[derive(Debug, Clone)]
pub struct VerifyThrottle {
    pool: PgPool,
}

impl VerifyThrottle {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Counts one run for `organization` in the window of `now`, or returns how long until the
    /// window ends when the organization has used its runs.
    pub async fn take(
        &self,
        organization: OrganizationId,
        now: Timestamp,
    ) -> Result<Result<(), Duration>, DbError> {
        let start = window_start(now);
        if take_window(
            &self.pool,
            &verify_counter_key(organization),
            start,
            VERIFY_LIMIT,
        )
        .await?
        {
            Ok(Ok(()))
        } else {
            Ok(Err(clock::until(now, clock::add(start, WINDOW))))
        }
    }
}

/// The result of comparing claimed inputs with an entry's input digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputComparison {
    /// `HMAC-SHA-256(salt, canonical claimed inputs)` equals the entry's input digest.
    Matches,
    DoesNotMatch,
    /// The payload, and with it the salt, was erased: nothing can be compared any more.
    SaltErased,
}

/// Forensic comparison (decision B3): whether `claimed` inputs (label and text, in call order)
/// are the ones entry `entry` was computed over, while its salt exists. `None` when the
/// organization has no such entry. This is not verification: a mismatch says only that these
/// are not the inputs.
pub async fn compare_inputs(
    tx: &mut TenantTx,
    entry: AiAuditEntryId,
    claimed: &[(&str, &str)],
) -> Result<Option<InputComparison>, DbError> {
    let Some((digest, salt)) = repo::ai_audit::digest_and_salt(tx, entry).await? else {
        return Ok(None);
    };
    Ok(Some(match salt {
        None => InputComparison::SaltErased,
        Some(salt) => {
            let canonical = canonical_inputs(claimed.iter().copied());
            if keyed_digest(&salt, &canonical) == digest {
                InputComparison::Matches
            } else {
                InputComparison::DoesNotMatch
            }
        }
    }))
}

/// One entry of the log as the read API shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiAuditEntry {
    pub id: AiAuditEntryId,
    pub business_unit_id: BusinessUnitId,
    pub candidate_id: CandidateId,
    pub purpose: Option<Purpose>,
    pub consent_id: ConsentId,
    pub feature: String,
    pub llm_purpose: String,
    pub provider: String,
    pub model: String,
    pub prompt_version: String,
    pub weights: Weights,
    /// Comparison only (decision B3).
    pub input_digest: [u8; 32],
    pub payload_digest: [u8; 32],
    pub usage_record_id: Option<uuid::Uuid>,
    pub request_id: String,
    pub occurred_at: Timestamp,
    pub chain_version: i32,
    pub chain_seq: i64,
    pub prev_hash: [u8; 32],
    pub row_hash: [u8; 32],
    /// `false` once the payload was erased with the candidate.
    pub has_payload: bool,
}

impl AiAuditEntry {
    /// The entry as a reader sees it. `criterion_names` is what the read selected with
    /// `criterion_names!`.
    pub(crate) fn from_row(
        row: ChainRow,
        has_payload: bool,
        criterion_names: Option<&str>,
    ) -> Self {
        let mut weights = Weights::from_stored(&row.weights);
        name_criteria(&mut weights, criterion_names);
        Self {
            id: AiAuditEntryId::from_uuid(row.id),
            business_unit_id: BusinessUnitId::from_uuid(row.business_unit_id),
            candidate_id: CandidateId::from_uuid(row.candidate_id),
            purpose: Purpose::parse(&row.purpose),
            consent_id: ConsentId::from_uuid(row.consent_id),
            weights,
            feature: row.feature,
            llm_purpose: row.llm_purpose,
            provider: row.provider,
            model: row.model,
            prompt_version: row.prompt_version,
            input_digest: row.input_digest,
            payload_digest: row.payload_digest,
            usage_record_id: row.usage_record_id,
            request_id: row.request_id,
            occurred_at: Timestamp::from_microsecond(row.occurred_at_micros)
                .unwrap_or(Timestamp::MAX),
            chain_version: row.chain_version,
            chain_seq: row.chain_seq,
            prev_hash: row.prev_hash,
            row_hash: row.row_hash,
            has_payload,
        }
    }
}

/// The filters of the log's read API.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AiAuditFilter {
    pub business_unit_id: Option<BusinessUnitId>,
    pub candidate_id: Option<CandidateId>,
}

/// Where the next page starts: the `chain_seq` of the last entry shown, newest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AiAuditCursor(pub i64);

impl AiAuditCursor {
    /// URL-safe Base64 of the position.
    pub fn encode(self) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("seq:{}", self.0))
    }

    /// The cursor `text` names, or `None` when it is not one [`AiAuditCursor::encode`] wrote.
    pub fn decode(text: &str) -> Option<Self> {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(text)
            .ok()?;
        let seq: i64 = std::str::from_utf8(&bytes)
            .ok()?
            .strip_prefix("seq:")?
            .parse()
            .ok()?;
        (seq >= 1).then_some(Self(seq))
    }
}

/// A row that records its criteria by ID shows each name while the erasable payload holds it,
/// and the ID after erasure (ADR 0016 A6). The stored bytes do not change.
fn name_criteria(weights: &mut Weights, names: Option<&str>) {
    let names: BTreeMap<uuid::Uuid, String> = names
        .and_then(|names| serde_json::from_str(names).ok())
        .unwrap_or_default();
    for criterion in &mut weights.criteria {
        if let Some(id) = criterion.criterion_id.filter(|_| criterion.name.is_empty()) {
            criterion.name = names.get(&id).cloned().unwrap_or_else(|| id.to_string());
        }
    }
}

/// Up to `limit` entries of the transaction's organization that match `filter`, newest first,
/// before `after`.
pub async fn list(
    tx: &mut TenantTx,
    filter: AiAuditFilter,
    after: Option<AiAuditCursor>,
    limit: u32,
) -> Result<Vec<AiAuditEntry>, DbError> {
    let rows = repo::ai_audit::list(
        tx,
        filter.business_unit_id,
        filter.candidate_id,
        after.map(|cursor| cursor.0),
        i64::from(limit),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|listed| {
            AiAuditEntry::from_row(
                listed.row,
                listed.has_payload,
                listed.criterion_names.as_deref(),
            )
        })
        .collect())
}

/// Resolve only screening entries on this page. The chain and payloads stay intact.
pub(super) async fn hidden_screening_entries<'a>(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    rows: impl Iterator<Item = &'a ChainRow>,
) -> Result<std::collections::HashSet<Uuid>, DbError> {
    let mut entries: std::collections::HashSet<_> = rows
        .filter(|row| {
            matches!(
                row.feature.as_str(),
                "screening.transcription" | "screening.score"
            )
        })
        .map(|row| row.id)
        .collect();
    let ids: Vec<_> = entries.iter().copied().collect();
    let verified =
        repo::messaging_sessions::verified_screening_entries(tx, unit, candidate, &ids).await?;
    entries.retain(|id| !verified.contains(id));
    Ok(entries)
}

/// An AI evaluation of a candidate, as the privacy portal lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiEvaluationSummary {
    pub recipient_unverified: bool,
    pub id: AiAuditEntryId,
    pub occurred_at: Timestamp,
    pub purpose: Option<Purpose>,
    pub feature: String,
    pub provider: String,
    pub model: String,
}

/// The position of one entry in a candidate's history: newest first, then by ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvaluationCursor {
    pub occurred_at_micros: i64,
    pub id: Uuid,
}

/// The first instant a PostgreSQL `timestamptz` holds (4714-11-24 BC), in microseconds from
/// the Unix epoch. Its last one is after the last one of [`Timestamp`].
const EARLIEST_STORABLE_MICROS: i64 = -210_866_803_200_000_000;

impl EvaluationCursor {
    /// URL-safe Base64 of the position.
    pub fn encode(self) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(format!("at:{}:{}", self.occurred_at_micros, self.id))
    }

    /// The cursor `text` names, or `None` when it is not one [`EvaluationCursor::encode`] wrote.
    pub fn decode(text: &str) -> Option<Self> {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(text)
            .ok()?;
        let (micros, id) = std::str::from_utf8(&bytes)
            .ok()?
            .strip_prefix("at:")?
            .split_once(':')?;
        let occurred_at_micros = micros.parse().ok()?;
        Timestamp::from_microsecond(occurred_at_micros).ok()?;
        if occurred_at_micros < EARLIEST_STORABLE_MICROS {
            return None;
        }
        Some(Self {
            occurred_at_micros,
            id: Uuid::parse_str(id).ok()?,
        })
    }
}

/// One page of a candidate's AI evaluations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluationPage {
    pub items: Vec<AiEvaluationSummary>,
    /// `None` on the last page.
    pub next: Option<EvaluationCursor>,
}

/// Up to `limit` AI evaluations of one candidate of `unit` after `after`, newest first. It reads
/// one row more than it returns, never the rest of the history.
pub async fn for_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    after: Option<EvaluationCursor>,
    limit: u32,
) -> Result<EvaluationPage, DbError> {
    let mut rows = repo::ai_audit::for_candidate(
        tx,
        unit,
        candidate,
        after.map(|cursor| (cursor.occurred_at_micros, cursor.id)),
        i64::from(limit) + 1,
    )
    .await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next = rows.last().filter(|_| more).map(|last| EvaluationCursor {
        occurred_at_micros: last.occurred_at_micros,
        id: last.id,
    });
    let hidden = hidden_screening_entries(tx, unit, candidate, rows.iter()).await?;
    let items = rows
        .into_iter()
        .map(|row| AiEvaluationSummary {
            recipient_unverified: hidden.contains(&row.id),
            id: AiAuditEntryId::from_uuid(row.id),
            occurred_at: Timestamp::from_microsecond(row.occurred_at_micros)
                .unwrap_or(Timestamp::MAX),
            purpose: Purpose::parse(&row.purpose),
            feature: row.feature,
            provider: row.provider,
            model: row.model,
        })
        .collect();
    Ok(EvaluationPage { items, next })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn a_cursor_decodes_exactly_when_postgresql_holds_its_time(
            micros in Timestamp::MIN.as_microsecond()..=Timestamp::MAX.as_microsecond(),
        ) {
            let cursor = EvaluationCursor { occurred_at_micros: micros, id: Uuid::nil() };
            let held = micros >= -210_866_803_200_000_000;
            prop_assert_eq!(EvaluationCursor::decode(&cursor.encode()), held.then_some(cursor));
        }
    }

    #[test]
    fn weights_round_trip_and_read_leniently() {
        let weights = Weights {
            components: None,
            talent_search: None,
            criteria: vec![WeightedCriterion {
                criterion_id: None,
                name: "rust".to_owned(),
                weight: 3,
            }],
        };
        assert_eq!(Weights::from_stored(&weights.to_stored()), weights);
        assert_eq!(
            Weights::from_stored(r#"{"criteria":[{"name":"x"}],"later":1}"#),
            Weights {
                components: None,
                talent_search: None,
                criteria: vec![WeightedCriterion {
                    criterion_id: None,
                    name: "x".to_owned(),
                    weight: 0
                }]
            }
        );
        assert_eq!(Weights::from_stored("not json"), Weights::default());
    }

    #[test]
    fn talent_search_weights_store_constants_and_survive_a_later_kind() {
        let empty = Weights {
            talent_search: Some(TalentSearchWeights::default()),
            ..Weights::default()
        };
        assert_eq!(empty.to_stored(), r#"{"criteria":[],"talent_search":{}}"#);

        let later = Weights::from_stored(
            r#"{"talent_search":{"kind":"later","rrf_k":60,"filter":{"skills":[]}}}"#,
        );
        assert_eq!(
            later.talent_search,
            Some(TalentSearchWeights {
                kind: None,
                rrf_k: Some(60),
                filter: Some(Default::default()),
            })
        );
    }

    #[test]
    fn the_candidate_view_keeps_the_kind_and_rrf_k_of_every_kind() {
        for kind in [
            TalentSearchKind::Structured,
            TalentSearchKind::Natural,
            TalentSearchKind::Rediscovery,
        ] {
            // A new kind fails to compile here until its candidate view is stated.
            let stored = match kind {
                TalentSearchKind::Structured => {
                    r#"{"criteria":[],"talent_search":{"kind":"structured","rrf_k":60}}"#
                }
                TalentSearchKind::Natural => {
                    r#"{"criteria":[],"talent_search":{"kind":"natural","rrf_k":60}}"#
                }
                TalentSearchKind::Rediscovery => {
                    r#"{"criteria":[],"talent_search":{"kind":"rediscovery","rrf_k":60}}"#
                }
            };
            // The filter of a run is job data, so the candidate's view drops it.
            let mut weights = Weights::from_stored(stored);
            if let Some(talent) = weights.talent_search.as_mut() {
                talent.filter = Some(crate::talent::rediscovery::RunFilter {
                    experience: Some(crate::talent::rediscovery::RunExperience { min_years: 5 }),
                    ..Default::default()
                });
            }
            assert_eq!(
                weights.talent_search.as_ref().and_then(|t| t.kind),
                Some(kind)
            );
            assert_eq!(weights.candidate_view().to_stored(), stored);
        }
    }

    #[test]
    fn verify_keys_differ_per_organization_and_from_other_limits() {
        let a = OrganizationId::new();
        assert_ne!(
            verify_counter_key(a),
            verify_counter_key(OrganizationId::new())
        );
        assert_eq!(verify_counter_key(a), verify_counter_key(a));
    }

    proptest! {
        #[test]
        fn cursors_round_trip(seq in 1i64..i64::MAX) {
            prop_assert_eq!(AiAuditCursor::decode(&AiAuditCursor(seq).encode()), Some(AiAuditCursor(seq)));
        }

        #[test]
        fn foreign_text_is_not_a_cursor(text in "[A-Za-z0-9_-]{0,12}") {
            if let Some(cursor) = AiAuditCursor::decode(&text) {
                prop_assert_eq!(cursor.encode(), text);
            }
        }
    }
}
