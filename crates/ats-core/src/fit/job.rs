//! `evaluate_application_fit_job` and `reevaluate_job_fit` (resume matching spec §§7.6, 7.11;
//! ADR 0016 A3 to A6). The queues belong to the workers.
//!
//! An evaluation reads in one transaction and calls no provider under a lock. Criterion vectors
//! describe the job and are computed first; only then does the consent guard read the candidate's
//! skills and take the ticket for the one candidate call. The committing transaction checks every
//! input again, so a score of superseded inputs is never stored.

mod explain;

pub use explain::{ExplanationTurns, request_explanation};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::claims;
use super::read::{self, Evaluation, JobFacts, Subject};
use super::score::{self, CriterionSimilarities, Evidence, Score, similarity_per_mille};
use crate::ai::{
    AiCallContext, AttemptCheck, AttemptRefusal, BoxFuture, CandidateCallError,
    CandidateEmbeddings, Clock, EmbedRequest, EmbeddingSupport, Embeddings, Label, LlmError,
    LlmGateway, ProviderKind, RefusalReason, UntrustedInput,
};
use crate::candidates::identity::DigestKeys;
use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::ids::{AiAuditEntryId, BusinessUnitId, CandidateId, ConsentId, JobId, OrganizationId};
use crate::pipeline::events::{self, EventKind, NewEvent};
use crate::privacy::ai_audit::{
    self, NewScoreEntry, ScoreComponents, ScoreEmbeddings, WeightedCriterion, Weights,
};
use crate::privacy::ai_inputs::{self, SkillInput};
use crate::privacy::audit::{
    Actor, AuditEvent, DispatchedCall, EvaluatedInputs, NewAuditEntry, Subject as AuditSubject,
};
use crate::privacy::guard::{
    ConsentError, ConsentProof, ConsentTicket, require_active_consent, require_active_consents_many,
};
use crate::queue::{EvaluateFitInput, ReevaluateFitInput, ResumeQueue};
use crate::repo::{self, tenant_sql};
use crate::resumes::ParsedProfile;
use crate::resumes::profile::{Month, normalize_name};
use crate::talent::EmbeddingConfiguration;
use crate::tenancy::{TenantScope, TenantTx};

/// The gateway purpose of the criterion vectors, which carry no candidate data.
pub const PURPOSE_JOB_EMBED: &str = "job.embed";
/// The gateway purpose of the skill vectors.
pub const PURPOSE_FIT_EMBED: &str = "fit.embed";
/// The AI audit feature of a stored score.
const FEATURE: &str = "fit.score";
/// The version of the rules of §6.7, in each audit row.
const SCORING_VERSION: &str = "fit1";
/// The tries of the transaction that ends a dispatched call.
const FINALIZE_TRIES: u32 = 5;
/// The applications of a job read at a time when they are evaluated again.
const REEVALUATE_PAGE: i64 = 500;

const CRITERION_VECTORS: &str = "\
SELECT criterion_id, text_digest, provider, model, dimensions, config_digest
FROM job_criterion_embeddings
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3";

/// The stored skill vectors of each parse, under its candidate and grant.
const SKILL_VECTORS: &str = "\
SELECT v.resume_parse_id, v.skill_index, v.text_digest, v.provider, v.model, v.dimensions,
  v.config_digest
FROM unnest($3::uuid[], $4::uuid[], $5::uuid[]) AS wanted(candidate, parse, grant_id)
JOIN candidate_skill_embeddings v ON v.candidate_id = wanted.candidate
  AND v.resume_parse_id = wanted.parse AND v.consent_grant_id = wanted.grant_id
WHERE /*tenant*/v.organization_id = $1 AND v.business_unit_id = $2";

const STORE_CRITERION: &str = "\
INSERT INTO job_criterion_embeddings (organization_id, business_unit_id, job_id, criterion_id,
    text_digest, provider, model, dimensions, config_digest, embedding)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::vector)
ON CONFLICT (job_id, criterion_id, model) DO UPDATE SET text_digest = EXCLUDED.text_digest,
    provider = EXCLUDED.provider, dimensions = EXCLUDED.dimensions,
    config_digest = EXCLUDED.config_digest, embedding = EXCLUDED.embedding";

const STORE_SKILL: &str = "\
INSERT INTO candidate_skill_embeddings (organization_id, business_unit_id, candidate_id,
    resume_parse_id, skill_index, text_digest, provider, model, dimensions, config_digest,
    embedding, consent_grant_id)
VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11::vector, $12)
ON CONFLICT (resume_parse_id, skill_index, model) DO UPDATE SET
    text_digest = EXCLUDED.text_digest, provider = EXCLUDED.provider,
    dimensions = EXCLUDED.dimensions, config_digest = EXCLUDED.config_digest,
    embedding = EXCLUDED.embedding, consent_grant_id = EXCLUDED.consent_grant_id";

/// The cached vectors of another configuration digest than `$n`; all of them without one.
const DROP_CRITERION_VECTORS: &str = "\
DELETE FROM job_criterion_embeddings
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND ($4::text IS NULL OR config_digest <> $4)";

const DROP_SKILL_VECTORS: &str = "\
DELETE FROM candidate_skill_embeddings
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND resume_parse_id = $4 AND ($5::text IS NULL OR config_digest <> $5)";

/// The cosine of each criterion vector with each skill vector (ADR 0016 A5). Vectors of one
/// configuration digest have one number of dimensions.
const COSINES: &str = "\
SELECT c.criterion_id, s.skill_index, 1 - (c.embedding <=> s.embedding) AS cosine
FROM job_criterion_embeddings c
JOIN candidate_skill_embeddings s
  ON s.organization_id = c.organization_id AND s.business_unit_id = c.business_unit_id
  AND s.config_digest = c.config_digest
WHERE /*tenant*/c.organization_id = $1 AND c.business_unit_id = $2 AND c.job_id = $3
  AND s.resume_parse_id = $4 AND s.consent_grant_id = $5 AND c.config_digest = $6
  AND c.criterion_id = ANY($7) AND s.skill_index = ANY($8)";

/// The write is the compare-and-set of §7.6: a newer evaluation is never replaced.
const INSERT_EVALUATION: &str = "\
INSERT INTO application_fit_evaluations (id, organization_id, business_unit_id, application_id,
    application_created_at, candidate_id, job_id, resume_parse_id, settings, settings_version,
    criteria_digest, consent_grant_id, config_digest, overall_skill_sim, recent_skill_sim,
    seniority_fit, fit_raw, score_halves, score_100, tier, criteria_details, ai_audit_entry_id,
    revision, evaluated_at)
SELECT $1, $2, $3, a.id, a.created_at, a.candidate_id, a.job_id, $5, $6::jsonb, $7, $8, $9, $10,
    $11, $12, $13, $14, $15, $16, $17, $18::jsonb, $19, 1, to_timestamp($20::float8 / 1000000)
FROM applications a
WHERE /*tenant*/a.organization_id = $2 AND a.business_unit_id = $3 AND a.id = $4
ON CONFLICT DO NOTHING";

const REPLACE_EVALUATION: &str = "\
UPDATE application_fit_evaluations SET id = $1, resume_parse_id = $5, settings = $6::jsonb,
    settings_version = $7, criteria_digest = $8, consent_grant_id = $9, config_digest = $10,
    overall_skill_sim = $11, recent_skill_sim = $12, seniority_fit = $13, fit_raw = $14,
    score_halves = $15, score_100 = $16, tier = $17, criteria_details = $18::jsonb,
    ai_audit_entry_id = $19, revision = revision + 1,
    evaluated_at = to_timestamp($20::float8 / 1000000)
WHERE /*tenant*/organization_id = $2 AND business_unit_id = $3 AND application_id = $4
  AND revision = $21";

/// The audit row of a score, named before it is appended, and the time both rows carry.
#[derive(Debug, Clone, Copy)]
struct Record {
    entry: AiAuditEntryId,
    at: Timestamp,
}

/// The job could not finish and the queue runs it again. Fixed text: it is logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a scoring job needs a retry")]
pub struct Retry;

impl From<DbError> for Retry {
    fn from(_: DbError) -> Self {
        Retry
    }
}

impl From<sqlx::Error> for Retry {
    fn from(_: sqlx::Error) -> Self {
        Retry
    }
}

/// Whether an application of the job belongs to a candidate with a parsed or parsing resume. A
/// job with none has nothing to score again, so its change needs no queue.
pub async fn has_resumes(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(
        "SELECT EXISTS (SELECT 1 FROM applications a
         JOIN resume_parses p
           ON p.organization_id = a.organization_id AND p.business_unit_id = a.business_unit_id
           AND p.candidate_id = a.candidate_id
         WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.job_id = $3)",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(job.as_uuid())
    .fetch_one(tx.conn())
    .await?)
}

/// Asks, in the transaction that opened the job or changed its criteria, for its applications to
/// be scored again.
pub async fn request_reevaluation(
    queue: &dyn ResumeQueue,
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<(), DbError> {
    let input = ReevaluateFitInput {
        organization_id: tx.organization_id().as_uuid(),
        business_unit_id: unit.as_uuid(),
        job_id: job.as_uuid(),
    };
    queue.reevaluate_fit(tx.conn(), &input).await
}

/// Asks for one application to be scored, in the transaction that checked its candidate's
/// consent.
pub async fn request_evaluation(
    queue: &dyn ResumeQueue,
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<(), DbError> {
    let input = EvaluateFitInput {
        organization_id: tx.organization_id().as_uuid(),
        business_unit_id: unit.as_uuid(),
        application_id: application,
        in_bulk: false,
    };
    // One live task per application, so two requests do not both pay. Only the request takes
    // this key: a running task holds it, so what that task asks for itself must not.
    let key = format!("requested:{}:{application}", input.organization_id);
    queue
        .evaluate_fit_if_absent(tx.conn(), &input, &key)
        .await?;
    Ok(())
}

/// Gives an application fresh claims on both paid calls. Only a request by staff does this.
pub async fn reset_claims(tx: &mut TenantTx, application: Uuid) -> Result<(), DbError> {
    claims::clear(tx, application, None).await
}

/// What the scoring jobs need.
#[derive(Clone)]
pub struct FitJobs {
    pub pool: PgPool,
    pub keys: DigestKeys,
    pub gateway: LlmGateway,
    pub queue: Arc<dyn ResumeQueue>,
    pub clock: Arc<dyn Clock>,
    pub lock_timeout: Duration,
}

/// One application to score.
#[derive(Debug, Clone, Copy)]
struct Target {
    organization: OrganizationId,
    unit: BusinessUnitId,
    application: Uuid,
    /// Part of a pass over many applications ([`EvaluateFitInput::in_bulk`]).
    in_bulk: bool,
}

/// A text to embed, with the digest a stored vector must carry to be reused.
struct Wanted {
    criterion: Uuid,
    text: String,
    digest: [u8; 32],
}

/// A stored vector that may be reused.
#[derive(Clone)]
struct Held {
    provider: ProviderKind,
    model: String,
    config_digest: String,
}

/// What the cheap check found to score.
struct Plan {
    candidate: CandidateId,
    job_id: Uuid,
    job: JobFacts,
    configuration: EmbeddingConfiguration,
    /// The run is a re-score: it scores from stored vectors and never calls the provider.
    vectors_only: bool,
    /// The stored key cannot be used, so nothing may be handed off to a full evaluation.
    unusable: bool,
    /// The stored evaluation, whose revision is the value of the compare-and-set.
    stored: Option<Evaluation>,
    /// The scoring parse and its grant.
    evidence: (Uuid, Uuid),
    /// Criteria whose stored vector is reused.
    reused: HashMap<Uuid, Held>,
    missing: Vec<Wanted>,
}

/// What the guarded read gave for the candidate call.
struct Scoring {
    parse: Uuid,
    ticket: ConsentTicket,
    skills: Vec<SkillInput>,
    reused: HashMap<u16, Held>,
    /// The claim on the candidate call this run is about to make.
    claim: Option<Uuid>,
}

/// How the run ended. `sent` lists the usage records of the requests that reached the provider.
enum End {
    Vectors(Option<Box<CandidateEmbeddings>>),
    Failed { sent: Vec<Uuid>, again: bool },
    Superseded { sent: Vec<Uuid> },
    ConsentChanged { sent: Vec<Uuid> },
}

impl End {
    fn sent(&self) -> &[Uuid] {
        match self {
            Self::Vectors(embeddings) => embeddings.as_ref().map_or(&[], |e| &e.sent),
            Self::Failed { sent, .. }
            | Self::Superseded { sent }
            | Self::ConsentChanged { sent } => sent,
        }
    }

    fn dispatched(&self) -> bool {
        match self {
            Self::Vectors(embeddings) => embeddings.is_some(),
            // Accounting that fails after the first request lists nothing.
            Self::Failed { .. } => true,
            Self::Superseded { sent } | Self::ConsentChanged { sent } => !sent.is_empty(),
        }
    }
}

/// What [`FitJobs::store`] did.
enum Stored {
    Score,
    /// An input is no longer what was read.
    Superseded,
    /// A cached vector is of another space than what the provider answers in now, which holds the
    /// digest of this run's replies, or `None` when the run got no reply.
    StaleCache(Option<String>),
    /// The replies of this run are of different spaces.
    Disagreement,
}

/// Everything the committing transaction needs.
struct Call {
    target: Target,
    plan: Plan,
    criterion_vectors: Option<Embeddings>,
    scoring: Scoring,
    /// The key of this run's candidate call (ADR 0016 A3).
    attempt_key: String,
    request_id: String,
}

/// Every outbound attempt is for the parse the application is still scored from.
struct StillScored<'a> {
    keys: &'a DigestKeys,
    target: Target,
    parse: Uuid,
    now: Timestamp,
}

impl AttemptCheck for StillScored<'_> {
    fn check<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        _proof: &'a ConsentProof,
    ) -> BoxFuture<'a, Result<(), AttemptRefusal>> {
        Box::pin(async move {
            let subject = subject(tx, self.keys, &self.target, self.now)
                .await
                .map_err(AttemptRefusal::Unavailable)?;
            match subject.and_then(|subject| subject.eligible()) {
                Some((parse, _)) if parse == self.parse => Ok(()),
                _ => Err(AttemptRefusal::Refused("superseded")),
            }
        })
    }
}

async fn subject(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    target: &Target,
    now: Timestamp,
) -> Result<Option<Subject>, DbError> {
    Ok(
        read::subjects(tx, keys, target.unit, &[target.application], now)
            .await?
            .pop(),
    )
}

/// Whether the candidate call ended before any request left, so its claim is given back.
/// Accounting that fails after the first request lists nothing, so it never does.
fn sent_nothing(error: &CandidateCallError) -> bool {
    match error {
        CandidateCallError::Llm(_)
        | CandidateCallError::TicketMismatch
        | CandidateCallError::NoInputs => true,
        CandidateCallError::AttemptRefused { sent, .. } => sent.is_empty(),
        CandidateCallError::AuthorizationUnavailable { .. }
        | CandidateCallError::AccountingUnavailable { .. }
        | CandidateCallError::AfterDispatch { .. } => false,
    }
}

/// The active `ai_scoring` grant under the candidate lock, or `None`.
async fn active_grant(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<Option<ConsentProof>, DbError> {
    match require_active_consent(tx, unit, candidate, Purpose::AiScoring, now).await {
        Ok(proof) => Ok(Some(proof)),
        Err(
            ConsentError::NoActiveConsent { .. }
            | ConsentError::CandidateAnonymized
            | ConsentError::NotFound,
        ) => Ok(None),
        Err(ConsentError::Database(error)) => Err(error),
        Err(other @ ConsentError::ProofFromAnotherTransaction) => {
            Err(DbError::Query(Box::new(other)))
        }
    }
}

async fn skip(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    ai_audit::record_skip(
        tx,
        unit,
        candidate,
        Purpose::AiScoring,
        FEATURE,
        Actor::System,
        None,
        now,
    )
    .await
}

fn text_digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

fn held(row: &sqlx::postgres::PgRow) -> Result<(Vec<u8>, usize, Held), DbError> {
    let provider = row
        .try_get::<&str, _>("provider")?
        .parse::<ProviderKind>()
        .map_err(|_| DbError::Query("a stored vector names no provider".into()))?;
    let dimensions = usize::try_from(row.try_get::<i32, _>("dimensions")?).unwrap_or_default();
    Ok((
        row.try_get("text_digest")?,
        dimensions,
        Held {
            provider,
            model: row.try_get("model")?,
            config_digest: row.try_get("config_digest")?,
        },
    ))
}

/// pgvector's text input form.
fn vector_text(vector: &[f32]) -> String {
    let values: Vec<String> = vector.iter().map(f32::to_string).collect();
    format!("[{}]", values.join(","))
}

/// The stored criterion vectors of the job that `configuration` may reuse, and the criteria that
/// lack one.
async fn criterion_vectors(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job_id: Uuid,
    job: &JobFacts,
    configuration: &EmbeddingConfiguration,
) -> Result<(HashMap<Uuid, Held>, Vec<Wanted>), Retry> {
    let rows = sqlx::query(&tenant_sql(CRITERION_VECTORS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job_id)
        .fetch_all(tx.conn())
        .await?;
    let mut stored: HashMap<Uuid, Vec<(Vec<u8>, usize, Held)>> = HashMap::new();
    for row in &rows {
        stored
            .entry(row.try_get("criterion_id")?)
            .or_default()
            .push(held(row)?);
    }
    let mut reused = HashMap::new();
    let mut missing = Vec::new();
    for criterion in &job.criteria {
        let text = normalize_name(&criterion.name);
        if text.is_empty() {
            continue;
        }
        let digest = text_digest(&text);
        let found = stored.get(&criterion.id).into_iter().flatten().find(
            |(stored_digest, dimensions, held)| {
                stored_digest[..] == digest
                    && configuration.digest(*dimensions) == held.config_digest
            },
        );
        match found {
            Some((_, _, held)) => {
                reused.insert(criterion.id, held.clone());
            }
            None => missing.push(Wanted {
                criterion: criterion.id,
                text,
                digest,
            }),
        }
    }
    Ok((reused, missing))
}

/// The stored vectors of each parse of `evidence`, by parse.
async fn skill_vector_rows(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    evidence: &[(&ConsentProof, Uuid)],
) -> Result<HashMap<Uuid, Vec<sqlx::postgres::PgRow>>, DbError> {
    let candidates: Vec<Uuid> = evidence
        .iter()
        .map(|(proof, _)| proof.candidate_id().as_uuid())
        .collect();
    let parses: Vec<Uuid> = evidence.iter().map(|&(_, parse)| parse).collect();
    let grants: Vec<Uuid> = evidence
        .iter()
        .map(|(proof, _)| proof.consent_id().as_uuid())
        .collect();
    let rows = sqlx::query(&tenant_sql(SKILL_VECTORS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(&candidates)
        .bind(&parses)
        .bind(&grants)
        .fetch_all(tx.conn())
        .await?;
    let mut found: HashMap<Uuid, Vec<_>> = HashMap::new();
    for row in rows {
        found
            .entry(row.try_get("resume_parse_id")?)
            .or_default()
            .push(row);
    }
    Ok(found)
}

/// The vectors among `rows` that `configuration` may reuse for `skills`.
fn reusable_skills(
    skills: &[SkillInput],
    rows: &[sqlx::postgres::PgRow],
    configuration: &EmbeddingConfiguration,
) -> Result<HashMap<u16, Held>, DbError> {
    let mut reused = HashMap::new();
    for row in rows {
        let index = u16::try_from(row.try_get::<i16, _>("skill_index")?).unwrap_or_default();
        let (digest, dimensions, held) = held(row)?;
        let current = skills
            .iter()
            .any(|s| skill_index(s) == index && s.text_digest[..] == digest[..])
            && configuration.digest(dimensions) == held.config_digest;
        if current {
            reused.insert(index, held);
        }
    }
    Ok(reused)
}

/// The one configuration digest of the vectors of a score: `None` when there is none, or more
/// than one.
fn one_digest<'a>(digests: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut digests = digests.into_iter();
    let first = digests.next()?;
    digests.all(|digest| digest == first).then_some(first)
}

/// The skills of the scoring parse, and the stored vectors of them that `configuration` may
/// reuse.
async fn skill_vectors(
    tx: &mut TenantTx,
    target: Target,
    proof: &ConsentProof,
    parse: Uuid,
    configuration: &EmbeddingConfiguration,
) -> Result<(Vec<SkillInput>, HashMap<u16, Held>), Retry> {
    let skills = ai_inputs::skill_names(tx, proof, parse)
        .await
        .map_err(|_| Retry)?;
    let rows = skill_vector_rows(tx, target.unit, &[(proof, parse)])
        .await?
        .remove(&parse)
        .unwrap_or_default();
    let reused = reusable_skills(&skills, &rows, configuration)?;
    Ok((skills, reused))
}

/// Whether the stored evaluation was made from the evidence and the criteria of now, which a
/// re-score needs.
fn same_evidence(stored: &Evaluation, evidence: (Uuid, Uuid), job: &JobFacts) -> bool {
    evidence == (stored.resume_parse_id, stored.consent_grant_id)
        && stored.criteria_digest == job.criteria_digest
}

impl FitJobs {
    async fn begin(&self, organization: OrganizationId) -> Result<TenantTx, DbError> {
        TenantTx::begin_guarded(
            &self.pool,
            &TenantScope::new(organization),
            self.lock_timeout,
        )
        .await
    }

    /// Scores one application (§7.6). A score that is current, or cannot be computed, changes
    /// nothing: every read derives its reason.
    pub async fn evaluate(&self, input: EvaluateFitInput) -> Result<(), Retry> {
        let target = Target {
            organization: OrganizationId::from_uuid(input.organization_id),
            unit: BusinessUnitId::from_uuid(input.business_unit_id),
            application: input.application_id,
            in_bulk: input.in_bulk,
        };
        let Some(plan) = self.check(target, false).await? else {
            return Ok(());
        };
        let request_id = Uuid::new_v4().to_string();
        let criterion_vectors = if plan.missing.is_empty() {
            None
        } else {
            match self.embed_criteria(target, &plan, &request_id).await {
                Ok(embeddings) => {
                    // Paid for, so kept even when the run ends before its score.
                    if self
                        .keep_criteria(target, &plan, &embeddings)
                        .await
                        .is_err()
                    {
                        tracing::warn!("the criterion vectors could not be stored ahead");
                    }
                    Some(embeddings)
                }
                // Reported on read from the configuration.
                Err(LlmError::NotConfigured | LlmError::Unsupported { .. }) => return Ok(()),
                // The budget does not come back within the retries. A first request may have been
                // sent: the gateway reserves tokens again before each retry.
                Err(LlmError::BudgetExhausted { .. }) => return Ok(()),
                Err(_) => return Err(Retry),
            }
        };
        let Some(scoring) = self.authorize(target, &plan, true).await? else {
            return Ok(());
        };
        let missing: Vec<_> = scoring
            .skills
            .iter()
            .filter(|skill| !scoring.reused.contains_key(&skill_index(skill)))
            .map(|skill| skill.input.clone())
            .collect();
        let end = if missing.is_empty() {
            End::Vectors(None)
        } else {
            let ctx = AiCallContext {
                organization_id: target.organization.as_uuid(),
                purpose: PURPOSE_FIT_EMBED,
                request_id: request_id.clone(),
            };
            let check = StillScored {
                keys: &self.keys,
                target,
                parse: scoring.parse,
                now: self.clock.now(),
            };
            let result = self
                .gateway
                .embed_for_candidate(&ctx, &scoring.ticket, missing, &check)
                .await;
            if let (Err(error), Some(claim)) = (&result, scoring.claim)
                && sent_nothing(error)
            {
                self.give_back(target, plan.candidate, claim).await;
            }
            match result {
                Ok(embeddings) => End::Vectors(Some(Box::new(embeddings))),
                Err(CandidateCallError::AttemptRefused { reason, sent }) => match reason {
                    RefusalReason::Consent => End::ConsentChanged { sent },
                    RefusalReason::Superseded | RefusalReason::Feature(_) => {
                        End::Superseded { sent }
                    }
                },
                Err(
                    CandidateCallError::AuthorizationUnavailable { sent }
                    | CandidateCallError::AccountingUnavailable { sent },
                ) => End::Failed { sent, again: true },
                Err(CandidateCallError::AfterDispatch { cause, sent }) => End::Failed {
                    again: claims::may_ask_again(&cause),
                    sent,
                },
                // Nothing was sent.
                // The budget does not come back within the retries.
                Err(CandidateCallError::Llm(
                    LlmError::NotConfigured
                    | LlmError::Unsupported { .. }
                    | LlmError::BudgetExhausted { .. },
                )) => return Ok(()),
                Err(_) => return Err(Retry),
            }
        };
        let call = Call {
            target,
            plan,
            criterion_vectors,
            scoring,
            attempt_key: format!("{PURPOSE_FIT_EMBED}:{}", Uuid::new_v4()),
            request_id,
        };
        self.finish(&call, &end).await
    }

    /// Takes back the claim of a call that sent nothing. When this fails the claim stays, which
    /// costs one of five calls and never one more. The candidate is locked first: the trigger of
    /// a claim locks the ranking state, which an erasure holds while it deletes the claims.
    async fn give_back(&self, target: Target, candidate: CandidateId, claim: Uuid) {
        let done: Result<(), DbError> = async {
            let mut tx = self.begin(target.organization).await?;
            sqlx::query(&tenant_sql(
                "SELECT 1 FROM candidates
                 WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
                 FOR SHARE",
            ))
            .bind(target.organization.as_uuid())
            .bind(target.unit.as_uuid())
            .bind(candidate.as_uuid())
            .execute(tx.conn())
            .await?;
            claims::give_back(&mut tx, claim).await?;
            tx.commit().await
        }
        .await;
        if done.is_err() {
            tracing::warn!("a claim on an AI call that sent nothing could not be given back");
        }
    }

    /// `rescore_application_fit_job` (§6.8): the score of a stored evaluation under the settings
    /// of now, from its stored vectors and with no provider call. An evaluation of other
    /// evidence, or one that lacks a vector, is evaluated in full instead. A key that cannot be
    /// used leaves such an evaluation as it is.
    pub async fn rescore(&self, input: EvaluateFitInput) -> Result<(), Retry> {
        let target = Target {
            organization: OrganizationId::from_uuid(input.organization_id),
            unit: BusinessUnitId::from_uuid(input.business_unit_id),
            application: input.application_id,
            in_bulk: input.in_bulk,
        };
        let Some(plan) = self.check(target, true).await? else {
            return Ok(());
        };
        // Removed since the fan-out read it: what removed it asks for a new one.
        let Some(stored) = &plan.stored else {
            return Ok(());
        };
        if !same_evidence(stored, plan.evidence, &plan.job) {
            return self.hand_off(target, &plan).await;
        }
        if !plan.missing.is_empty() {
            return self.hand_off(target, &plan).await;
        }
        let Some(scoring) = self.authorize(target, &plan, false).await? else {
            return Ok(());
        };
        if scoring
            .skills
            .iter()
            .any(|skill| !scoring.reused.contains_key(&skill_index(skill)))
        {
            return self.hand_off(target, &plan).await;
        }
        let call = Call {
            target,
            plan,
            criterion_vectors: None,
            scoring,
            attempt_key: format!("{PURPOSE_FIT_EMBED}:{}", Uuid::new_v4()),
            request_id: Uuid::new_v4().to_string(),
        };
        self.finish(&call, &End::Vectors(None)).await
    }

    /// The applications of `job_id` among `applications` that [`Self::rescore`] would score
    /// from what is stored, so with no provider call. It reads in the caller's transaction, in
    /// a number of statements that does not depend on the applications, and writes nothing.
    pub(crate) async fn scores_from_vectors(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        job_id: Uuid,
        applications: &[Uuid],
        configuration: &EmbeddingConfiguration,
    ) -> Result<HashSet<Uuid>, Retry> {
        let now = self.clock.now();
        let Some(job) = read::jobs(tx, unit, &[job_id]).await?.remove(&job_id) else {
            return Ok(HashSet::new());
        };
        if job.criteria.is_empty() {
            return Ok(HashSet::new());
        }
        let (criteria, missing) = criterion_vectors(tx, unit, job_id, &job, configuration).await?;
        if !missing.is_empty() {
            return Ok(HashSet::new());
        }
        let subjects = read::subjects(tx, &self.keys, unit, applications, now).await?;
        let evaluations = read::evaluations(tx, unit, applications).await?;
        let scored: Vec<_> = subjects
            .iter()
            .filter(|subject| subject.job == job_id)
            .filter_map(|subject| {
                let evidence = subject.eligible()?;
                let stored = evaluations.get(&subject.application)?;
                same_evidence(stored, evidence, &job).then_some((
                    subject.application,
                    CandidateId::from_uuid(subject.candidate),
                    evidence.0,
                ))
            })
            .collect();
        let candidates: Vec<CandidateId> = scored.iter().map(|one| one.1).collect();
        let proofs =
            require_active_consents_many(tx, unit, &candidates, &[Purpose::AiScoring], now).await?;
        let consented: Vec<_> = scored
            .iter()
            .filter_map(|&(application, candidate, parse)| {
                Some((application, proofs.get(&candidate)?.first()?, parse))
            })
            .collect();
        let evidence: Vec<_> = consented
            .iter()
            .map(|&(_, proof, parse)| (proof, parse))
            .collect();
        let skills = ai_inputs::skill_names_many(tx, &evidence)
            .await
            .map_err(|_| Retry)?;
        let vectors = skill_vector_rows(tx, unit, &evidence).await?;
        let mut found = HashSet::new();
        for (application, _, parse) in consented {
            let skills = skills.get(&parse).ok_or(Retry)?;
            let rows = vectors.get(&parse).map_or(&[][..], Vec::as_slice);
            let reused = reusable_skills(skills, rows, configuration)?;
            let digests = criteria
                .values()
                .chain(reused.values())
                .map(|held| held.config_digest.as_str());
            if skills
                .iter()
                .all(|skill| reused.contains_key(&skill_index(skill)))
                && one_digest(digests).is_some()
            {
                found.insert(application);
            }
        }
        Ok(found)
    }

    /// Asks for a full evaluation of the application. While the job is not open this asks for
    /// nothing, since an evaluation can call the provider: the next opening asks.
    async fn hand_off(&self, target: Target, plan: &Plan) -> Result<(), Retry> {
        if !plan.job.open || plan.unusable {
            return Ok(());
        }
        let mut tx = self.begin(target.organization).await?;
        self.enqueue(&mut tx, &target).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The cheap check, which locks nothing and calls no provider. A key that cannot be used
    /// ends the run, unless it scores from stored vectors only.
    async fn check(&self, target: Target, vectors_only: bool) -> Result<Option<Plan>, Retry> {
        let mut tx = self.begin(target.organization).await?;
        let now = self.clock.now();
        let Some(subject) = subject(&mut tx, &self.keys, &target, now).await? else {
            return Ok(None);
        };
        let candidate = CandidateId::from_uuid(subject.candidate);
        if subject.grant.is_none() {
            skip(&mut tx, target.unit, candidate, now).await?;
            tx.commit().await?;
            return Ok(None);
        }
        let Some(evidence) = subject.eligible() else {
            return Ok(None);
        };
        let Some(job) = read::jobs(&mut tx, target.unit, &[subject.job])
            .await?
            .remove(&subject.job)
        else {
            return Ok(None);
        };
        if job.criteria.is_empty() {
            return Ok(None);
        }
        let support = self
            .gateway
            .embedding_support(&mut tx, false)
            .await
            .map_err(|_| Retry)?;
        let evaluation: Option<Evaluation> =
            read::evaluations(&mut tx, target.unit, &[target.application])
                .await?
                .remove(&target.application);
        if evaluation
            .as_ref()
            .is_some_and(|stored| stored.is_current(&subject, &job, &support))
        {
            // A change that keeps the score can still make the explanation stale (§7.9).
            request_explanation(&*self.queue, &mut tx, target.unit, target.application).await?;
            tx.commit().await?;
            return Ok(None);
        }
        let (configuration, unusable) = match support {
            EmbeddingSupport::Configured(configuration) => (configuration, false),
            EmbeddingSupport::Unusable(configuration) if vectors_only => (configuration, true),
            _ => return Ok(None),
        };

        let (reused, missing) =
            criterion_vectors(&mut tx, target.unit, subject.job, &job, &configuration).await?;
        Ok(Some(Plan {
            candidate,
            job_id: subject.job,
            job,
            configuration,
            vectors_only,
            unusable,
            stored: evaluation,
            evidence,
            reused,
            missing,
        }))
    }

    async fn embed_criteria(
        &self,
        target: Target,
        plan: &Plan,
        request_id: &str,
    ) -> Result<Embeddings, LlmError> {
        let label = Label::new("job_criterion").expect("a valid label");
        let ctx = AiCallContext {
            organization_id: target.organization.as_uuid(),
            purpose: PURPOSE_JOB_EMBED,
            request_id: request_id.to_owned(),
        };
        let request = EmbedRequest {
            inputs: plan
                .missing
                .iter()
                .map(|wanted| UntrustedInput::new(label, wanted.text.as_str()))
                .collect(),
        };
        self.gateway.embed(&ctx, request).await
    }

    /// Stores the criterion vectors before anything can end the run, unless the criteria or the
    /// embedding configuration changed during the call. They are not candidate data, so this
    /// takes no consent and no claim. `finish` writes them again with the score.
    async fn keep_criteria(
        &self,
        target: Target,
        plan: &Plan,
        vectors: &Embeddings,
    ) -> Result<(), DbError> {
        let mut tx = self.begin(target.organization).await?;
        repo::jobs::get_for_scoring(&mut tx, target.unit, JobId::from_uuid(plan.job_id)).await?;
        let job = read::jobs(&mut tx, target.unit, &[plan.job_id])
            .await?
            .remove(&plan.job_id);
        let support = self
            .gateway
            .embedding_support(&mut tx, true)
            .await
            .map_err(|_| DbError::Query("the embedding configuration cannot be read".into()))?;
        let unchanged = job.is_some_and(|job| job.criteria_digest == plan.job.criteria_digest)
            && matches!(&support, EmbeddingSupport::Configured(c) if *c == plan.configuration);
        if unchanged {
            store_criteria(&mut tx, &target, plan, vectors).await?;
        }
        tx.commit().await
    }

    /// The guard, the scoring parse's skills and the ticket, under one transaction.
    /// With `calls`, a missing skill vector is claimed here, committed before the call; with no
    /// claim left or still waiting, the run ends.
    async fn authorize(
        &self,
        target: Target,
        plan: &Plan,
        calls: bool,
    ) -> Result<Option<Scoring>, Retry> {
        let mut tx = self.begin(target.organization).await?;
        let now = self.clock.now();
        let Some(proof) = active_grant(&mut tx, target.unit, plan.candidate, now).await? else {
            skip(&mut tx, target.unit, plan.candidate, now).await?;
            tx.commit().await?;
            return Ok(None);
        };
        let Some((parse, grant)) = subject(&mut tx, &self.keys, &target, now)
            .await?
            .and_then(|subject| subject.eligible())
        else {
            return Ok(None);
        };
        if grant != proof.consent_id().as_uuid() {
            return Ok(None);
        }
        let (skills, reused) =
            skill_vectors(&mut tx, target, &proof, parse, &plan.configuration).await?;
        let missing = skills
            .iter()
            .any(|skill| !reused.contains_key(&skill_index(skill)));
        let mut claim = None;
        if calls && missing {
            let support = EmbeddingSupport::Configured(plan.configuration.clone());
            let inputs = read::inputs_digest(parse, grant, &plan.job, &support);
            let mut input_hash = [0; 32];
            hex::decode_to_slice(&inputs, &mut input_hash).map_err(|_| Retry)?;
            let wanted = claims::Claimed {
                unit: target.unit,
                candidate: plan.candidate.as_uuid(),
                application: target.application,
                purpose: PURPOSE_FIT_EMBED,
                input_hash,
            };
            claim = claims::take(&mut tx, &wanted, now).await?;
            if claim.is_none() {
                return Ok(None);
            }
        }
        let ticket = proof.ticket();
        tx.commit().await?;
        Ok(Some(Scoring {
            claim,
            parse,
            ticket,
            skills,
            reused,
        }))
    }

    /// Ends the run. A candidate call is never made again because this failed: the same result is
    /// finalized again here, and a run that still cannot be is left as it is.
    async fn finish(&self, call: &Call, end: &End) -> Result<(), Retry> {
        for tries in 1..=FINALIZE_TRIES {
            match self.finalize(call, end).await {
                Ok(()) => return Ok(()),
                Err(_) if tries < FINALIZE_TRIES => {
                    let jitter = u64::from(Uuid::new_v4().as_bytes()[0]);
                    tokio::time::sleep(Duration::from_millis(100 * u64::from(tries) + jitter))
                        .await;
                }
                Err(error) => {
                    if !end.dispatched() {
                        return Err(error.into());
                    }
                    tracing::error!(
                        application_id = %call.target.application,
                        "a dispatched skill embedding could not be finalized"
                    );
                }
            }
        }
        Ok(())
    }

    /// One transaction: the locks of §4 in order, the claim of the call's key, the re-checks, and
    /// the single outcome.
    async fn finalize(&self, call: &Call, end: &End) -> Result<(), DbError> {
        let Call { target, plan, .. } = call;
        let mut tx = self.begin(target.organization).await?;
        let now = self.clock.now();
        let proof = active_grant(&mut tx, target.unit, plan.candidate, now).await?;
        sqlx::query(&tenant_sql(
            "SELECT 1 FROM applications
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
             FOR SHARE",
        ))
        .bind(target.organization.as_uuid())
        .bind(target.unit.as_uuid())
        .bind(target.application)
        .execute(tx.conn())
        .await?;
        repo::jobs::get_for_scoring(&mut tx, target.unit, JobId::from_uuid(plan.job_id)).await?;
        claims::lock(&mut tx, target.application, PURPOSE_FIT_EMBED).await?;
        let support = self
            .gateway
            .embedding_support(&mut tx, true)
            .await
            .map_err(|_| DbError::Query("the embedding configuration cannot be read".into()))?;
        // A re-score under a key that cannot be used asks for no full evaluation.
        let hand_off = !(plan.vectors_only && matches!(support, EmbeddingSupport::Unusable(_)));
        let dispatched = end.dispatched();
        if dispatched && !claim(&mut tx, call.target, &call.attempt_key, now).await? {
            return Ok(());
        }
        let same_grant = proof
            .as_ref()
            .filter(|proof| proof.matches(&call.scoring.ticket));
        match end {
            _ if same_grant.is_none() => {
                self.discard(&mut tx, call, end, Some(proof.as_ref()), now)
                    .await?;
                // Under a newer grant the purge parses the resume again; this asks too.
                if proof.is_some() && hand_off {
                    self.ask_again(&mut tx, target).await?;
                }
            }
            End::ConsentChanged { .. } => {
                self.discard(&mut tx, call, end, Some(proof.as_ref()), now)
                    .await?;
                if hand_off {
                    self.ask_again(&mut tx, target).await?;
                }
            }
            End::Failed { .. } => self.discard(&mut tx, call, end, None, now).await?,
            End::Superseded { .. } => {
                self.discard(&mut tx, call, end, None, now).await?;
                if hand_off {
                    self.ask_again(&mut tx, target).await?;
                }
            }
            End::Vectors(embeddings) => {
                let proof = same_grant.expect("checked above");
                sqlx::query("SAVEPOINT fit_score")
                    .execute(tx.conn())
                    .await?;
                let stored = self
                    .store(&mut tx, call, proof, embeddings.as_deref(), &support, now)
                    .await?;
                if !matches!(stored, Stored::Score) {
                    sqlx::query("ROLLBACK TO SAVEPOINT fit_score")
                        .execute(tx.conn())
                        .await?;
                }
                match stored {
                    Stored::Score => {
                        claims::clear(&mut tx, target.application, Some(PURPOSE_FIT_EMBED)).await?;
                        request_explanation(&*self.queue, &mut tx, target.unit, target.application)
                            .await?;
                    }
                    Stored::Superseded => {
                        self.discard(&mut tx, call, end, None, now).await?;
                        if hand_off {
                            self.ask_again(&mut tx, target).await?;
                        }
                    }
                    // Outside the savepoint: the next run finds no vector of the old space and
                    // embeds everything in one, so it cannot end here again.
                    // Under an unusable key nothing would embed them again, so they stay.
                    Stored::StaleCache(current) => {
                        if hand_off {
                            drop_vectors(&mut tx, call, current.as_deref()).await?;
                        }
                        self.discard(&mut tx, call, end, None, now).await?;
                        if hand_off {
                            self.ask_again(&mut tx, target).await?;
                        }
                    }
                    // Asking again would pay again for a provider that does not settle.
                    Stored::Disagreement => {
                        let failed = End::Failed {
                            sent: end.sent().to_vec(),
                            again: false,
                        };
                        self.discard(&mut tx, call, &failed, None, now).await?;
                    }
                }
            }
        }
        tx.commit().await
    }

    /// A run that asks for itself again does not wait for the spacing of its claims.
    async fn ask_again(&self, tx: &mut TenantTx, target: &Target) -> Result<(), DbError> {
        claims::no_wait(tx, target.application, PURPOSE_FIT_EMBED, None).await?;
        self.enqueue(tx, target).await
    }

    async fn enqueue(&self, tx: &mut TenantTx, target: &Target) -> Result<(), DbError> {
        let input = EvaluateFitInput {
            organization_id: target.organization.as_uuid(),
            business_unit_id: target.unit.as_uuid(),
            application_id: target.application,
            in_bulk: target.in_bulk,
        };
        self.queue.evaluate_fit(tx.conn(), &input).await
    }

    /// The content-free record of a candidate call whose result is not stored. A run that sent
    /// nothing leaves none. `consent` is set when the grant the call began under is gone.
    async fn discard(
        &self,
        tx: &mut TenantTx,
        call: &Call,
        end: &End,
        consent: Option<Option<&ConsentProof>>,
        now: Timestamp,
    ) -> Result<(), DbError> {
        if !end.dispatched() {
            return Ok(());
        }
        let support = EmbeddingSupport::Configured(call.plan.configuration.clone());
        let ticket = &call.scoring.ticket;
        let dispatched = DispatchedCall {
            parse_id: call.scoring.parse,
            attempt_key: call.attempt_key.clone(),
            usage_record_ids: end.sent().to_vec(),
            evaluation: Some(EvaluatedInputs {
                application_id: call.target.application,
                inputs: read::inputs_digest(
                    call.scoring.parse,
                    ticket.consent_id().as_uuid(),
                    &call.plan.job,
                    &support,
                ),
            }),
        };
        let event = match (end, consent) {
            (End::Failed { again, .. }, None) => AuditEvent::AiFailedAfterCall {
                feature: FEATURE,
                failure_code: if *again {
                    claims::ASK_AGAIN_CODE
                } else {
                    "provider_error"
                },
                provider: None,
                model: None,
                call: dispatched,
            },
            (_, Some(latest)) => AuditEvent::AiDiscardedConsentChanged {
                purpose: Purpose::AiScoring,
                feature: FEATURE,
                consent_id: ticket.consent_id(),
                latest_consent_id: latest.map(ConsentProof::consent_id),
                call: Some(dispatched),
            },
            (_, None) => AuditEvent::AiDiscardedSuperseded {
                purpose: Purpose::AiScoring,
                feature: FEATURE,
                call: dispatched,
            },
        };
        repo::audit_logs::append(
            tx,
            &NewAuditEntry {
                business_unit_id: Some(call.target.unit),
                actor: Actor::System,
                subject: AuditSubject::Candidate(call.plan.candidate),
                event,
                trace_id: None,
                occurred_at: now,
            },
        )
        .await?;
        // No trigger reads the audit trail, and a failed call changes what the ranking says.
        super::ranking::refresh(tx, call.plan.candidate.as_uuid()).await?;
        Ok(())
    }

    /// Stores the vectors, the score and its audit row. Unless it answers [`Stored::Score`], the
    /// caller takes back what this wrote.
    async fn store(
        &self,
        tx: &mut TenantTx,
        call: &Call,
        proof: &ConsentProof,
        embeddings: Option<&CandidateEmbeddings>,
        support: &EmbeddingSupport,
        now: Timestamp,
    ) -> Result<Stored, DbError> {
        let Call {
            target,
            plan,
            scoring,
            ..
        } = call;
        let configuration = match support {
            EmbeddingSupport::Configured(configuration) => configuration,
            EmbeddingSupport::Unusable(configuration) if plan.vectors_only => configuration,
            _ => return Ok(Stored::Superseded),
        };
        let grant = proof.consent_id().as_uuid();
        let parse = subject(tx, &self.keys, target, now)
            .await?
            .and_then(|subject| subject.eligible());
        let job = read::jobs(tx, target.unit, &[plan.job_id])
            .await?
            .remove(&plan.job_id);
        let Some(job) = job else {
            return Ok(Stored::Superseded);
        };
        if parse != Some((scoring.parse, grant))
            || job.settings_version != plan.job.settings_version
            || job.criteria_digest != plan.job.criteria_digest
            || *configuration != plan.configuration
        {
            return Ok(Stored::Superseded);
        }

        // Every vector of one score is of one configuration.
        let replies: BTreeSet<&str> = call
            .criterion_vectors
            .iter()
            .map(|e| e.config_digest.as_str())
            .chain(embeddings.map(|e| e.embeddings.config_digest.as_str()))
            .collect();
        if replies.len() > 1 {
            return Ok(Stored::Disagreement);
        }
        let digests = plan
            .reused
            .values()
            .chain(scoring.reused.values())
            .map(|held| held.config_digest.as_str())
            .chain(replies.iter().copied());
        let Some(digest) = one_digest(digests) else {
            let current = replies.first().map(|digest| (*digest).to_owned());
            return Ok(Stored::StaleCache(current));
        };
        let digest = digest.to_owned();

        if let Some(vectors) = &call.criterion_vectors {
            store_criteria(tx, target, plan, vectors).await?;
        }
        if let Some(sent) = embeddings {
            let new = scoring
                .skills
                .iter()
                .filter(|skill| !scoring.reused.contains_key(&skill_index(skill)));
            let vectors = &sent.embeddings;
            for (skill, vector) in new.zip(&vectors.vectors) {
                sqlx::query(STORE_SKILL)
                    .bind(target.organization.as_uuid())
                    .bind(target.unit.as_uuid())
                    .bind(plan.candidate.as_uuid())
                    .bind(scoring.parse)
                    .bind(i16::try_from(skill.index).unwrap_or(i16::MAX))
                    .bind(&skill.text_digest[..])
                    .bind(vectors.provider.as_str())
                    .bind(&vectors.model)
                    .bind(i32::try_from(vectors.dimensions).unwrap_or(i32::MAX))
                    .bind(&vectors.config_digest)
                    .bind(vector_text(vector))
                    .bind(grant)
                    .execute(tx.conn())
                    .await?;
            }
        }

        let row = sqlx::query(&tenant_sql(
            "SELECT parsed_profile_json::text AS profile,
                    to_char(received_on, 'YYYY-MM') AS received_on
             FROM resume_parses
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
        ))
        .bind(target.organization.as_uuid())
        .bind(target.unit.as_uuid())
        .bind(scoring.parse)
        .fetch_one(tx.conn())
        .await?;
        let profile: ParsedProfile = serde_json::from_str(row.try_get("profile")?)
            .map_err(|_| DbError::Query("a stored profile does not parse".into()))?;
        let received = Month::parse(row.try_get("received_on")?)
            .ok_or_else(|| DbError::Query("a parse holds no month of receipt".into()))?;
        let score = compute(tx, target, plan, scoring, &profile, received, &digest)
            .await?
            // §6.6 keeps a component used in every stored setting.
            .ok_or_else(|| DbError::Query("the match settings use no component".into()))?;

        // Chosen before the evaluation is written, so that one write stores both: a second one
        // would refresh the ranking state again while the job gate is held.
        let record = Record {
            entry: AiAuditEntryId::new(),
            at: now,
        };
        if !write(tx, call, &job, grant, &digest, &score, record).await? {
            return Ok(Stored::Superseded);
        }
        // Only the first score of a card reaches the open boards, and not one of a bulk pass
        // (spec §7.10): those would send one event per application of a large job. A first one
        // is always an insert.
        if plan.stored.is_none() && !target.in_bulk {
            events::record(
                tx,
                target.unit,
                JobId::from_uuid(plan.job_id),
                NewEvent::new(EventKind::CandidatesChanged).applications([target.application]),
            )
            .await?;
        }
        self.audit(tx, record, call, proof, embeddings, &score)
            .await?;
        if embeddings.is_some() {
            sqlx::query(&tenant_sql(
                "UPDATE ai_call_finalizations SET ai_audit_entry_id = $4
                 WHERE /*tenant*/organization_id = $1 AND subject_id = $2
                   AND call_attempt_key = $3",
            ))
            .bind(target.organization.as_uuid())
            .bind(target.application)
            .bind(&call.attempt_key)
            .bind(record.entry.as_uuid())
            .execute(tx.conn())
            .await?;
        }
        Ok(Stored::Score)
    }

    /// The chain holds criterion IDs, weights and settings; the names are erasable (A6).
    async fn audit(
        &self,
        tx: &mut TenantTx,
        record: Record,
        call: &Call,
        proof: &ConsentProof,
        embeddings: Option<&CandidateEmbeddings>,
        score: &Score,
    ) -> Result<(), DbError> {
        let job = &call.plan.job;
        let settings = job.settings;
        let weights = Weights {
            criteria: job
                .criteria
                .iter()
                .map(|criterion| WeightedCriterion {
                    criterion_id: Some(criterion.id),
                    name: String::new(),
                    weight: u32::from(criterion.weight),
                })
                .collect(),
            talent_search: None,
            components: Some(ScoreComponents {
                overall_skill: u32::from(settings.weights.overall_skill),
                recent_skill: u32::from(settings.weights.recent_skill),
                seniority: u32::from(settings.weights.seniority),
                recency_window_months: u32::from(settings.recency_window_months),
                seniority_min_years: settings.seniority_level.map(|level| level.min_years()),
            }),
        };
        let names: BTreeMap<Uuid, &str> = job
            .criteria
            .iter()
            .map(|criterion| (criterion.id, criterion.name.as_str()))
            .collect();
        let mut outcome = json!({
            "criteria": names,
            "overall_skill_sim": score.overall_skill_sim,
            "recent_skill_sim": score.recent_skill_sim,
            "seniority_fit": score.seniority_fit,
            "fit_raw": score.fit_raw,
            "score_halves": score.score_halves,
            "criteria_details": score.details,
        });
        // What the score was computed from, for the input digest only.
        let texts: Vec<(&str, String)> = job
            .criteria
            .iter()
            .map(|c| ("job_criterion", normalize_name(&c.name)))
            .chain(
                call.scoring
                    .skills
                    .iter()
                    .map(|skill| (skill.input.label().as_str(), skill.input.text().to_owned())),
            )
            .collect();
        let inputs: Vec<(&str, &str)> = texts
            .iter()
            .map(|(label, text)| (*label, text.as_str()))
            .collect();
        let stored = call
            .scoring
            .reused
            .values()
            .next()
            .or_else(|| call.plan.reused.values().next());
        let embeddings = match embeddings {
            Some(sent) => {
                outcome["usage_record_ids"] = json!(sent.sent);
                ScoreEmbeddings::Sent(sent)
            }
            None => {
                let (provider, model) = match (stored, &call.criterion_vectors) {
                    (Some(held), _) => (held.provider, held.model.as_str()),
                    (None, Some(vectors)) => (vectors.provider, vectors.model.as_str()),
                    (None, None) => {
                        return Err(DbError::Query("a score used no vector".into()));
                    }
                };
                ScoreEmbeddings::Stored {
                    provider,
                    model,
                    inputs: &inputs,
                    request_id: &call.request_id,
                }
            }
        };
        ai_audit::append_score_as(
            tx,
            record.entry,
            proof,
            NewScoreEntry {
                embeddings,
                prompt_version: SCORING_VERSION,
                weights: &weights,
                resume_parse_id: call.scoring.parse,
                outcome: &outcome,
            },
            record.at,
        )
        .await
        .map_err(|error| DbError::Query(Box::new(error)))
    }

    /// `reevaluate_job_fit` (§7.6): every application of an open job with a scoring parse and no
    /// current evaluation. While the job is not open it does nothing: the next opening asks again.
    pub async fn reevaluate(&self, input: ReevaluateFitInput) -> Result<(), Retry> {
        let organization = OrganizationId::from_uuid(input.organization_id);
        let unit = BusinessUnitId::from_uuid(input.business_unit_id);
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(organization).await?;
            let Some(job) = read::jobs(&mut tx, unit, &[input.job_id])
                .await?
                .remove(&input.job_id)
            else {
                return Ok(());
            };
            if !job.open {
                return Ok(());
            }
            let page: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(
                "SELECT id FROM applications
                 WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
                   AND id > $4
                 ORDER BY id LIMIT $5",
            ))
            .bind(organization.as_uuid())
            .bind(unit.as_uuid())
            .bind(input.job_id)
            .bind(after)
            .bind(REEVALUATE_PAGE)
            .fetch_all(tx.conn())
            .await?;
            let Some(&last) = page.last() else {
                return Ok(());
            };
            after = last;
            let now = self.clock.now();
            let support = self
                .gateway
                .embedding_support(&mut tx, false)
                .await
                .map_err(|_| Retry)?;
            let subjects = read::subjects(&mut tx, &self.keys, unit, &page, now).await?;
            let evaluations = read::evaluations(&mut tx, unit, &page).await?;
            for subject in subjects {
                let current = evaluations
                    .get(&subject.application)
                    .is_some_and(|stored| stored.is_current(&subject, &job, &support));
                if current {
                    request_explanation(&*self.queue, &mut tx, unit, subject.application).await?;
                } else if subject.eligible().is_some() {
                    let target = Target {
                        organization,
                        unit,
                        application: subject.application,
                        in_bulk: true,
                    };
                    self.enqueue(&mut tx, &target).await?;
                }
            }
            tx.commit().await?;
        }
    }
}

/// Stores the vectors of the criteria that had none, in criterion order.
async fn store_criteria(
    tx: &mut TenantTx,
    target: &Target,
    plan: &Plan,
    vectors: &Embeddings,
) -> Result<(), DbError> {
    let mut wanted: Vec<(&Wanted, &Vec<f32>)> = plan.missing.iter().zip(&vectors.vectors).collect();
    // One order for every writer of a job's vectors.
    wanted.sort_unstable_by_key(|(wanted, _)| wanted.criterion);
    for (wanted, vector) in wanted {
        sqlx::query(STORE_CRITERION)
            .bind(target.organization.as_uuid())
            .bind(target.unit.as_uuid())
            .bind(plan.job_id)
            .bind(wanted.criterion)
            .bind(&wanted.digest[..])
            .bind(vectors.provider.as_str())
            .bind(&vectors.model)
            .bind(i32::try_from(vectors.dimensions).unwrap_or(i32::MAX))
            .bind(&vectors.config_digest)
            .bind(vector_text(vector))
            .execute(tx.conn())
            .await?;
    }
    Ok(())
}

/// Deletes the cached vectors of the job and of the parse that are not of `current`.
async fn drop_vectors(
    tx: &mut TenantTx,
    call: &Call,
    current: Option<&str>,
) -> Result<(), DbError> {
    let Call {
        target,
        plan,
        scoring,
        ..
    } = call;
    sqlx::query(&tenant_sql(DROP_CRITERION_VECTORS))
        .bind(target.organization.as_uuid())
        .bind(target.unit.as_uuid())
        .bind(plan.job_id)
        .bind(current)
        .execute(tx.conn())
        .await?;
    sqlx::query(&tenant_sql(DROP_SKILL_VECTORS))
        .bind(target.organization.as_uuid())
        .bind(target.unit.as_uuid())
        .bind(plan.candidate.as_uuid())
        .bind(scoring.parse)
        .bind(current)
        .execute(tx.conn())
        .await?;
    Ok(())
}

fn skill_index(skill: &SkillInput) -> u16 {
    u16::try_from(skill.index).unwrap_or(u16::MAX)
}

/// The database and arithmetic part of one evaluation: the cosines of the stored vectors, then
/// §6.7.
async fn compute(
    tx: &mut TenantTx,
    target: &Target,
    plan: &Plan,
    scoring: &Scoring,
    profile: &ParsedProfile,
    received: Month,
    digest: &str,
) -> Result<Option<Score>, DbError> {
    let indexes: Vec<u16> = scoring.skills.iter().map(skill_index).collect();
    let similarities = similarities(
        tx,
        target.unit,
        plan.job_id,
        scoring.parse,
        scoring.ticket.consent_id(),
        digest,
        &plan.job,
        &indexes,
    )
    .await?;
    let evidence = Evidence::of(profile, received, &indexes);
    Ok(score::score(&plan.job.settings, &evidence, &similarities))
}

/// Each criterion of `job` with its similarity to each skill of the parse that has a vector.
#[allow(clippy::too_many_arguments)]
async fn similarities(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job_id: Uuid,
    parse: Uuid,
    grant: ConsentId,
    digest: &str,
    job: &JobFacts,
    skills: &[u16],
) -> Result<Vec<CriterionSimilarities>, DbError> {
    let mut criteria: Vec<CriterionSimilarities> = job
        .criteria
        .iter()
        .map(|criterion| CriterionSimilarities {
            criterion_id: criterion.id,
            weight: criterion.weight,
            similarities: Vec::new(),
        })
        .collect();
    let ids: Vec<Uuid> = job.criteria.iter().map(|c| c.id).collect();
    let indexes: Vec<i16> = skills
        .iter()
        .map(|&index| i16::try_from(index).unwrap_or(i16::MAX))
        .collect();
    let rows = sqlx::query(&tenant_sql(COSINES))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job_id)
        .bind(parse)
        .bind(grant.as_uuid())
        .bind(digest)
        .bind(&ids)
        .bind(&indexes)
        .fetch_all(tx.conn())
        .await?;
    for row in rows {
        let id: Uuid = row.try_get("criterion_id")?;
        let index = u16::try_from(row.try_get::<i16, _>("skill_index")?).unwrap_or_default();
        let sim = similarity_per_mille(row.try_get("cosine")?);
        if let Some(criterion) = criteria.iter_mut().find(|c| c.criterion_id == id) {
            criterion.similarities.push((index, sim));
        }
    }
    Ok(criteria)
}

/// The compare-and-set write. `false` when the stored evaluation is no longer the one the run
/// started from.
async fn write(
    tx: &mut TenantTx,
    call: &Call,
    job: &JobFacts,
    grant: Uuid,
    digest: &str,
    score: &Score,
    record: Record,
) -> Result<bool, DbError> {
    let Call {
        target,
        plan,
        scoring,
        ..
    } = call;
    let settings = serde_json::to_string(&job.settings)
        .map_err(|_| DbError::Query("match settings do not serialize".into()))?;
    let details = serde_json::to_string(&score.details)
        .map_err(|_| DbError::Query("criterion details do not serialize".into()))?;
    let sql = tenant_sql(
        if plan.stored.as_ref().map(|stored| stored.revision).is_some() {
            REPLACE_EVALUATION
        } else {
            INSERT_EVALUATION
        },
    );
    let mut query = sqlx::query(&sql)
        .bind(Uuid::new_v4())
        .bind(target.organization.as_uuid())
        .bind(target.unit.as_uuid())
        .bind(target.application)
        .bind(scoring.parse)
        .bind(settings)
        .bind(job.settings_version)
        .bind(&job.criteria_digest[..])
        .bind(grant)
        .bind(digest)
        .bind(i32::from(score.overall_skill_sim))
        .bind(i32::from(score.recent_skill_sim))
        .bind(score.seniority_fit.map(i32::from))
        .bind(i32::from(score.fit_raw))
        .bind(i32::from(score.score_halves))
        .bind(i32::from(score.score_100()))
        .bind(score.tier().as_str())
        .bind(details)
        // The audit row is appended next, under this ID, in the same transaction.
        .bind(record.entry.as_uuid())
        .bind(record.at.as_microsecond() as f64);
    if let Some(revision) = plan.stored.as_ref().map(|stored| stored.revision) {
        query = query.bind(revision);
    }
    Ok(query.execute(tx.conn()).await?.rows_affected() == 1)
}

/// Claims the call's key. `false`: its one outcome is already written.
async fn claim(
    tx: &mut TenantTx,
    target: Target,
    attempt_key: &str,
    now: Timestamp,
) -> Result<bool, DbError> {
    let inserted = sqlx::query(
        "INSERT INTO ai_call_finalizations (organization_id, subject_kind, subject_id,
             call_attempt_key, created_at)
         VALUES ($1, 'application', $2, $3, to_timestamp($4::float8 / 1000000))
         ON CONFLICT DO NOTHING",
    )
    .bind(target.organization.as_uuid())
    .bind(target.application)
    .bind(attempt_key)
    .bind(now.as_microsecond() as f64)
    .execute(tx.conn())
    .await?;
    Ok(inserted.rows_affected() == 1)
}
