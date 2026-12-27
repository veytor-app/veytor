//! What an application is scored from now, and what every read says about its score (resume
//! matching spec §§5.1, 7.6). A stored evaluation is current only when it describes these inputs;
//! any other one is reported `pending`, and nothing of it is shown.
//!
//! Every function takes a page of applications and reads it in a fixed number of queries.

use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::current::current_explanation_inputs;
use super::score::criteria_digest;
use super::{
    CriterionDetail, ExplanationItem, ExplanationStatus, FitTier, MatchSettings,
    current_explanation, current_explanation_input,
};
use crate::ai::EmbeddingSupport;
use crate::candidates::identity::DigestKeys;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId};
use crate::jobs::{Criterion, Requirements};
use crate::repo::ai_audit::lock_candidate;
use crate::repo::{from_micros, tenant_sql};
use crate::resumes::ParsedProfile;
use crate::resumes::location::under_current_key;
use crate::tenancy::TenantTx;

/// Each application with the accepted resume documents it can use, the selected one first, then
/// the newest. A Fast Apply document counts once its submission is confirmed.
const APPLICATIONS: &str = "\
SELECT a.id AS application_id, a.candidate_id, a.job_id, c.email, c.phone,
  c.anonymized_at IS NOT NULL AS anonymized, d.id AS document_id, d.channel,
  d.sender_key_digest, s.contact_key_kind, s.contact_key_digest
FROM applications a
JOIN candidates c
  ON c.organization_id = a.organization_id AND c.business_unit_id = a.business_unit_id
  AND c.id = a.candidate_id
LEFT JOIN (candidate_documents d
  LEFT JOIN application_submissions s
    ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
    AND s.document_id = d.id)
  ON d.organization_id = a.organization_id AND d.business_unit_id = a.business_unit_id
  AND d.candidate_id = a.candidate_id
  AND (d.application_id = a.id OR d.id = a.resume_document_id)
  AND d.kind = 'resume' AND d.review_status = 'accepted'
  AND (d.channel <> 'fast_apply' OR s.confirmed_at IS NOT NULL)
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = ANY($3)
ORDER BY a.id, (d.id = a.resume_document_id) IS TRUE DESC, d.created_at DESC, d.id DESC";

/// Per document, its latest `succeeded` parse (the scoring parse), else its latest one.
const PARSES: &str = "\
SELECT DISTINCT ON (document_id) document_id, id, status, consent_grant_id
FROM resume_parses
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND document_id = ANY($3)
ORDER BY document_id, (status = 'succeeded') DESC, created_at DESC, id DESC";

/// The active `ai_scoring` grant of each candidate that has one.
const GRANTS: &str = "\
SELECT candidate_id, id FROM privacy_consents g
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = ANY($3)
  AND purpose = 'ai_scoring' AND action = 'granted'
  AND talvoro_consent_active(organization_id, business_unit_id, candidate_id, purpose, id,
        to_timestamp($4::float8 / 1000000))";

const JOBS: &str = "\
SELECT id, status, requirements_json::text AS requirements,
  match_settings::text AS match_settings, match_settings_version
FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)";

/// Each stored evaluation, with the dimensions of the vectors of its configuration.
const EVALUATIONS: &str = "\
SELECT e.application_id, e.resume_parse_id, e.settings_version, e.criteria_digest,
  e.consent_grant_id, e.config_digest, e.score_halves, e.tier, e.revision,
  (SELECT v.dimensions FROM job_criterion_embeddings v
   WHERE v.organization_id = e.organization_id AND v.business_unit_id = e.business_unit_id
     AND v.job_id = e.job_id AND v.config_digest = e.config_digest
   LIMIT 1) AS dimensions
FROM application_fit_evaluations e
WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2 AND e.application_id = ANY($3)";

/// The stored evaluation of one application, locked against its replacement until the read ends.
const DETAIL: &str = "\
SELECT e.application_id, e.resume_parse_id, e.settings_version, e.criteria_digest,
  e.consent_grant_id, e.config_digest, e.score_halves, e.tier, e.revision,
  (SELECT v.dimensions FROM job_criterion_embeddings v
   WHERE v.organization_id = e.organization_id AND v.business_unit_id = e.business_unit_id
     AND v.job_id = e.job_id AND v.config_digest = e.config_digest
   LIMIT 1) AS dimensions,
  e.overall_skill_sim, e.recent_skill_sim, e.seniority_fit, e.fit_raw,
  e.settings::text AS settings, e.criteria_details::text AS details, e.ai_audit_entry_id,
  (extract(epoch FROM e.evaluated_at) * 1000000)::bigint AS evaluated_at
FROM application_fit_evaluations e
WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2 AND e.application_id = $3
FOR SHARE OF e";

const PROFILE: &str = "\
SELECT parsed_profile_json::text AS profile
FROM resume_parses
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

/// The evaluations whose candidate call ended with no result, by the inputs it had.
const FAILURES: &str = "\
SELECT details ->> 'application_id' AS application_id, details ->> 'inputs' AS inputs
FROM audit_logs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
  AND subject ->> 'kind' = 'candidate' AND subject ->> 'id' = ANY($3::uuid[]::text[])
  AND action = 'ai.failed_after_call' AND details ->> 'application_id' = ANY($4::uuid[]::text[])
  AND details ->> 'feature' = 'fit.score'
  AND details ->> 'failure_code' IS DISTINCT FROM 'provider_unavailable'
UNION ALL
SELECT application_id::text, encode(input_hash, 'hex')
FROM ai_fit_call_claims
WHERE /*tenant*/organization_id = $1 AND application_id = ANY($4::uuid[])
  AND purpose = 'fit.embed' AND calls >= 5";

/// The resume an application is scored from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resume {
    /// No eligible resume document.
    None,
    /// A document with no parse that ended yet.
    Pending,
    Failed,
    /// The scoring parse.
    Parsed {
        parse: Uuid,
        document: Uuid,
        grant: Option<Uuid>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct Subject {
    pub application: Uuid,
    pub candidate: Uuid,
    pub job: Uuid,
    /// The candidate's active `ai_scoring` grant.
    pub grant: Option<Uuid>,
    pub resume: Resume,
}

impl Subject {
    /// The scoring parse when it was stored under the active grant (shared scoring eligibility).
    pub(crate) fn eligible(&self) -> Option<(Uuid, Uuid)> {
        let grant = self.grant?;
        match self.resume {
            Resume::Parsed {
                parse,
                grant: stored,
                ..
            } if stored == Some(grant) => Some((parse, grant)),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct JobFacts {
    pub open: bool,
    pub criteria: Vec<Criterion>,
    pub criteria_digest: [u8; 32],
    pub settings: MatchSettings,
    pub settings_version: i32,
}

#[derive(Debug, Clone)]
pub(crate) struct Evaluation {
    pub resume_parse_id: Uuid,
    pub settings_version: i32,
    pub criteria_digest: Vec<u8>,
    pub consent_grant_id: Uuid,
    pub config_digest: String,
    pub score_halves: u8,
    pub tier: FitTier,
    pub revision: i64,
    pub dimensions: Option<usize>,
}

impl Evaluation {
    /// The one rule for a current evaluation (§7.6, ADR 0016 A4).
    pub(crate) fn is_current(
        &self,
        subject: &Subject,
        job: &JobFacts,
        support: &EmbeddingSupport,
    ) -> bool {
        let (EmbeddingSupport::Configured(configuration)
        | EmbeddingSupport::Unusable(configuration)) = support
        else {
            return false;
        };
        subject.eligible() == Some((self.resume_parse_id, self.consent_grant_id))
            && self.settings_version == job.settings_version
            && self.criteria_digest == job.criteria_digest
            && self
                .dimensions
                .is_some_and(|dimensions| configuration.digest(dimensions) == self.config_digest)
    }
}

/// The inputs of one evaluation call as a digest of IDs and versions.
pub(crate) fn inputs_digest(
    parse: Uuid,
    grant: Uuid,
    job: &JobFacts,
    support: &EmbeddingSupport,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"talvoro.fit-inputs.v1\0");
    hasher.update(parse.as_bytes());
    hasher.update(grant.as_bytes());
    hasher.update(job.settings_version.to_be_bytes());
    hasher.update(job.criteria_digest);
    if let EmbeddingSupport::Configured(configuration) | EmbeddingSupport::Unusable(configuration) =
        support
    {
        hasher.update(configuration.digest(0).as_bytes());
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The subjects of `applications` in the unit. An application of an anonymized candidate, or of
/// no application of the unit, is left out.
pub(crate) async fn subjects(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    applications: &[Uuid],
    now: Timestamp,
) -> Result<Vec<Subject>, DbError> {
    let organization = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(APPLICATIONS))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(applications)
        .fetch_all(tx.conn())
        .await?;
    let mut found: Vec<Subject> = Vec::new();
    let mut documents: HashMap<Uuid, Uuid> = HashMap::new();
    for row in &rows {
        if row.try_get::<bool, _>("anonymized")? {
            continue;
        }
        let application: Uuid = row.try_get("application_id")?;
        if found
            .last()
            .is_none_or(|last| last.application != application)
        {
            found.push(Subject {
                application,
                candidate: row.try_get("candidate_id")?,
                job: row.try_get("job_id")?,
                grant: None,
                resume: Resume::None,
            });
        }
        let Some(document) = row.try_get::<Option<Uuid>, _>("document_id")? else {
            continue;
        };
        let email: Option<String> = row.try_get("email")?;
        let phone: Option<String> = row.try_get("phone")?;
        if !documents.contains_key(&application)
            && under_current_key(keys, organization, email.as_deref(), phone.as_deref(), row)?
        {
            documents.insert(application, document);
        }
    }

    let chosen: Vec<Uuid> = documents.values().copied().collect();
    let mut parses: HashMap<Uuid, Resume> = HashMap::new();
    for row in sqlx::query(&tenant_sql(PARSES))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(&chosen)
        .fetch_all(tx.conn())
        .await?
    {
        let document: Uuid = row.try_get("document_id")?;
        let resume = match row.try_get::<&str, _>("status")? {
            "succeeded" => Resume::Parsed {
                parse: row.try_get("id")?,
                document,
                grant: row.try_get("consent_grant_id")?,
            },
            "failed" => Resume::Failed,
            _ => Resume::Pending,
        };
        parses.insert(document, resume);
    }

    let candidates: Vec<Uuid> = found.iter().map(|subject| subject.candidate).collect();
    let mut grants: HashMap<Uuid, Uuid> = HashMap::new();
    for row in sqlx::query(&tenant_sql(GRANTS))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(&candidates)
        .bind(now.as_microsecond() as f64)
        .fetch_all(tx.conn())
        .await?
    {
        grants.insert(row.try_get("candidate_id")?, row.try_get("id")?);
    }
    for subject in &mut found {
        subject.grant = grants.get(&subject.candidate).copied();
        if let Some(document) = documents.get(&subject.application) {
            // A document without a parse row waits for one.
            subject.resume = parses.get(document).copied().unwrap_or(Resume::Pending);
        }
    }
    Ok(found)
}

pub(crate) async fn jobs(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, JobFacts>, DbError> {
    let rows = sqlx::query(&tenant_sql(JOBS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(ids)
        .fetch_all(tx.conn())
        .await?;
    let invalid = |_| DbError::Query("a stored job column does not parse".into());
    rows.iter()
        .map(|row| {
            let requirements: Requirements =
                serde_json::from_str(row.try_get("requirements")?).map_err(invalid)?;
            Ok((
                row.try_get("id")?,
                JobFacts {
                    open: row.try_get::<&str, _>("status")? == "open",
                    criteria_digest: criteria_digest(&requirements.criteria),
                    criteria: requirements.criteria,
                    settings: serde_json::from_str(row.try_get("match_settings")?)
                        .map_err(invalid)?,
                    settings_version: row.try_get("match_settings_version")?,
                },
            ))
        })
        .collect()
}

pub(crate) async fn evaluations(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    applications: &[Uuid],
) -> Result<HashMap<Uuid, Evaluation>, DbError> {
    let rows = sqlx::query(&tenant_sql(EVALUATIONS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(applications)
        .fetch_all(tx.conn())
        .await?;
    rows.iter().map(evaluation).collect()
}

fn evaluation(row: &PgRow) -> Result<(Uuid, Evaluation), DbError> {
    let tier = FitTier::parse(row.try_get("tier")?)
        .ok_or_else(|| DbError::Query("a stored tier is not known".into()))?;
    Ok((
        row.try_get("application_id")?,
        Evaluation {
            resume_parse_id: row.try_get("resume_parse_id")?,
            settings_version: row.try_get("settings_version")?,
            criteria_digest: row.try_get("criteria_digest")?,
            consent_grant_id: row.try_get("consent_grant_id")?,
            config_digest: row.try_get("config_digest")?,
            score_halves: u8::try_from(row.try_get::<i32, _>("score_halves")?).unwrap_or_default(),
            tier,
            revision: row.try_get("revision")?,
            dimensions: row
                .try_get::<Option<i32>, _>("dimensions")?
                .and_then(|dimensions| usize::try_from(dimensions).ok()),
        },
    ))
}

/// Why an application has no score to show (§7.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    NoConsent,
    NoResume,
    ParsePending,
    ParseFailed,
    NoCriteria,
    Stale,
    AiNotConfigured,
    CapabilityUnsupported,
    EvaluationFailed,
}

/// What a read says about an application's score.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Scored { score_halves: u8, tier: FitTier },
    Pending(Reason),
    NotScored(Reason),
}

fn standing(
    subject: &Subject,
    job: &JobFacts,
    evaluation: Option<&Evaluation>,
    support: &EmbeddingSupport,
    failed: &HashSet<(Uuid, String)>,
) -> Standing {
    if let Some(evaluation) = evaluation.filter(|e| e.is_current(subject, job, support)) {
        return Standing::Scored {
            score_halves: evaluation.score_halves,
            tier: evaluation.tier,
        };
    }
    let Some(grant) = subject.grant else {
        return Standing::NotScored(Reason::NoConsent);
    };
    let parse = match subject.resume {
        Resume::None => return Standing::NotScored(Reason::NoResume),
        Resume::Failed => return Standing::NotScored(Reason::ParseFailed),
        Resume::Pending => None,
        Resume::Parsed { .. } => subject.eligible().map(|(parse, _)| parse),
    };
    if job.criteria.is_empty() {
        return Standing::NotScored(Reason::NoCriteria);
    }
    let Some(parse) = parse else {
        return Standing::Pending(if evaluation.is_some() {
            Reason::Stale
        } else {
            Reason::ParsePending
        });
    };
    match support {
        EmbeddingSupport::NotConfigured => Standing::NotScored(Reason::AiNotConfigured),
        EmbeddingSupport::Unsupported => Standing::NotScored(Reason::CapabilityUnsupported),
        EmbeddingSupport::Configured(_) | EmbeddingSupport::Unusable(_) => {
            let inputs = inputs_digest(parse, grant, job, support);
            if failed.contains(&(subject.application, inputs)) {
                Standing::NotScored(Reason::EvaluationFailed)
            } else if matches!(support, EmbeddingSupport::Unusable(_)) {
                Standing::NotScored(Reason::AiNotConfigured)
            } else {
                Standing::Pending(Reason::Stale)
            }
        }
    }
}

/// The standing of each of `applications`, for the reads of a board page or of one application.
/// An application of an anonymized candidate has no entry.
pub async fn standings(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    support: &EmbeddingSupport,
    unit: BusinessUnitId,
    applications: &[Uuid],
    now: Timestamp,
) -> Result<HashMap<Uuid, Standing>, DbError> {
    if applications.is_empty() {
        return Ok(HashMap::new());
    }
    let subjects = subjects(tx, keys, unit, applications, now).await?;
    let job_ids: Vec<Uuid> = subjects.iter().map(|subject| subject.job).collect();
    let jobs = jobs(tx, unit, &job_ids).await?;
    let evaluations = evaluations(tx, unit, applications).await?;
    of_each(tx, unit, support, &subjects, &jobs, &evaluations).await
}

async fn of_each(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    support: &EmbeddingSupport,
    subjects: &[Subject],
    jobs: &HashMap<Uuid, JobFacts>,
    evaluations: &HashMap<Uuid, Evaluation>,
) -> Result<HashMap<Uuid, Standing>, DbError> {
    // Only an application that could be shown as failed costs the audit trail's read.
    let unscored: Vec<&Subject> = subjects
        .iter()
        .filter(|subject| {
            subject.eligible().is_some()
                && !evaluations.get(&subject.application).is_some_and(|e| {
                    jobs.get(&subject.job)
                        .is_some_and(|job| e.is_current(subject, job, support))
                })
        })
        .collect();
    let mut failed = HashSet::new();
    if !unscored.is_empty() {
        let candidates: Vec<Uuid> = unscored.iter().map(|subject| subject.candidate).collect();
        let ids: Vec<Uuid> = unscored.iter().map(|subject| subject.application).collect();
        for row in sqlx::query(&tenant_sql(FAILURES))
            .bind(tx.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(&candidates)
            .bind(&ids)
            .fetch_all(tx.conn())
            .await?
        {
            let application: String = row.try_get("application_id")?;
            if let Ok(application) = application.parse() {
                failed.insert((application, row.try_get("inputs")?));
            }
        }
    }
    Ok(subjects
        .iter()
        .filter_map(|subject| {
            let job = jobs.get(&subject.job)?;
            let evaluation = evaluations.get(&subject.application);
            Some((
                subject.application,
                standing(subject, job, evaluation, support, &failed),
            ))
        })
        .collect())
}

/// One criterion of a current evaluation, with the names the job and the parse hold for it.
/// Similarity and the recency factor are per mille.
#[derive(Clone)]
pub struct ScoredCriterion {
    pub criterion_id: Uuid,
    pub name: String,
    pub weight: u8,
    pub must_have: bool,
    pub similarity: u16,
    /// Candidate PII: resume text.
    pub best_skill: Option<String>,
    /// Candidate PII: resume text.
    pub best_recent_skill: Option<String>,
    pub months_since_used: Option<u16>,
    pub recency_factor: u16,
}

/// What a current evaluation stored.
#[derive(Clone)]
pub struct Scored {
    pub overall_skill_sim: u16,
    pub recent_skill_sim: u16,
    pub seniority_fit: Option<u16>,
    pub fit_raw: u16,
    pub settings: MatchSettings,
    /// In the order of the job's criteria.
    pub criteria: Vec<ScoredCriterion>,
    pub resume_parse_id: Uuid,
    pub ai_audit_entry_id: Option<Uuid>,
    pub evaluated_at: Timestamp,
}

/// The standing of one application of `candidate`, with its evaluation only when that is current.
/// `None` when there is nothing to read: the candidate is anonymized or not of the unit.
///
/// The candidate is locked first, `FOR SHARE`, as the consent guard does: a withdrawal, a new
/// grant and the purge wait for this transaction, so all it reads belongs to one grant.
pub async fn detail(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    support: &EmbeddingSupport,
    unit: BusinessUnitId,
    candidate: CandidateId,
    application: Uuid,
    now: Timestamp,
) -> Result<Option<(Standing, Option<Scored>)>, DbError> {
    if lock_candidate(tx, unit, candidate).await?.is_none() {
        return Ok(None);
    }
    let subjects = subjects(tx, keys, unit, &[application], now).await?;
    let Some(subject) = subjects.first() else {
        return Ok(None);
    };
    let jobs = jobs(tx, unit, &[subject.job]).await?;
    let Some(job) = jobs.get(&subject.job) else {
        return Ok(None);
    };
    let row = sqlx::query(&tenant_sql(DETAIL))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .fetch_optional(tx.conn())
        .await?;
    let evaluations: HashMap<Uuid, Evaluation> =
        row.iter().map(evaluation).collect::<Result<_, _>>()?;
    let standing = of_each(tx, unit, support, &subjects, &jobs, &evaluations)
        .await?
        .remove(&application);
    let Some(standing) = standing else {
        return Ok(None);
    };
    let scored = match row {
        Some(row) if matches!(standing, Standing::Scored { .. }) => {
            Some(scored(tx, unit, job, &row).await?)
        }
        _ => None,
    };
    Ok(Some((standing, scored)))
}

async fn scored(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: &JobFacts,
    row: &PgRow,
) -> Result<Scored, DbError> {
    let invalid = |_| DbError::Query("a stored evaluation does not parse".into());
    let per_mille = |value: i32| {
        u16::try_from(value).map_err(|_| DbError::Query("a stored score is out of range".into()))
    };
    let resume_parse_id: Uuid = row.try_get("resume_parse_id")?;
    let profile: String = sqlx::query_scalar(&tenant_sql(PROFILE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(resume_parse_id)
        .fetch_one(tx.conn())
        .await?;
    let profile: ParsedProfile = serde_json::from_str(&profile).map_err(invalid)?;
    let skill = |index: Option<u16>| {
        index
            .and_then(|index| profile.skills.get(usize::from(index)))
            .map(|skill| skill.name.clone())
    };
    let details: Vec<CriterionDetail> =
        serde_json::from_str(row.try_get("details")?).map_err(invalid)?;
    let criteria = job
        .criteria
        .iter()
        .filter_map(|criterion| {
            let detail = details
                .iter()
                .find(|detail| detail.criterion_id == criterion.id)?;
            Some(ScoredCriterion {
                criterion_id: criterion.id,
                name: criterion.name.clone(),
                weight: criterion.weight,
                must_have: criterion.must_have,
                similarity: detail.similarity,
                best_skill: skill(detail.best_skill_index),
                best_recent_skill: skill(detail.best_recent_skill_index),
                months_since_used: detail.months_since_used,
                recency_factor: detail.recency_factor,
            })
        })
        .collect();
    Ok(Scored {
        overall_skill_sim: per_mille(row.try_get("overall_skill_sim")?)?,
        recent_skill_sim: per_mille(row.try_get("recent_skill_sim")?)?,
        seniority_fit: row
            .try_get::<Option<i32>, _>("seniority_fit")?
            .map(per_mille)
            .transpose()?,
        fit_raw: per_mille(row.try_get("fit_raw")?)?,
        settings: serde_json::from_str(row.try_get("settings")?).map_err(invalid)?,
        criteria,
        resume_parse_id,
        ai_audit_entry_id: row.try_get("ai_audit_entry_id")?,
        evaluated_at: from_micros(row.try_get("evaluated_at")?),
    })
}

/// Whether the call for these inputs ended with no result.
const EXPLANATION_FAILED: &str = "\
SELECT EXISTS (SELECT 1 FROM audit_logs
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
      AND subject ->> 'kind' = 'candidate' AND subject ->> 'id' = $3::uuid::text
      AND action = 'ai.failed_after_call' AND details ->> 'application_id' = $4::uuid::text
      AND details ->> 'inputs' = $5
      AND details ->> 'failure_code' IS DISTINCT FROM 'provider_unavailable')
    OR EXISTS (SELECT 1 FROM ai_fit_call_claims
    WHERE /*tenant*/organization_id = $1 AND application_id = $4::uuid
      AND purpose = 'fit.explain' AND input_hash = decode($5, 'hex') AND calls >= 5)";

/// The applications of `$3`, each with the hash `$4` and the candidate `$5` at its place, that
/// have no explanation a read would show and no recorded failure of that hash. The failures are
/// read once: row-level security keeps `->>` out of the subject index, so a read per application
/// would scan the trail that often.
const UNEXPLAINED: &str = "\
WITH failed AS MATERIALIZED (
    SELECT l.details ->> 'application_id' AS application_id, l.details ->> 'inputs' AS inputs
    FROM audit_logs l
    WHERE /*tenant*/l.organization_id = $1 AND l.business_unit_id = $2
      AND l.subject ->> 'kind' = 'candidate' AND l.subject ->> 'id' = ANY($5::uuid[]::text[])
      AND l.action = 'ai.failed_after_call'
      AND l.details ->> 'failure_code' IS DISTINCT FROM 'provider_unavailable')
SELECT w.application_id
FROM unnest($3::uuid[], $4::bytea[], $5::uuid[]) AS w(application_id, input_hash, candidate_id)
WHERE NOT EXISTS (SELECT 1 FROM fit_explanations e
    WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2
      AND e.application_id = w.application_id AND e.input_hash = w.input_hash
      AND (e.status <> 'succeeded'
           OR talvoro_consent_active(e.organization_id, e.business_unit_id, e.candidate_id,
                  'ai_scoring', e.consent_grant_id, to_timestamp($6::float8 / 1000000))))
  AND NOT EXISTS (SELECT 1 FROM failed f
    WHERE f.application_id = w.application_id::text AND f.inputs = encode(w.input_hash, 'hex'))
  AND NOT EXISTS (SELECT 1 FROM ai_fit_call_claims k
    WHERE /*tenant*/k.organization_id = $1 AND k.application_id = w.application_id
      AND k.purpose = 'fit.explain' AND k.input_hash = w.input_hash
      AND NOT veytor_fit_claim_open(k.calls, k.claimed_at, to_timestamp($6::float8 / 1000000)))
ORDER BY w.application_id
LIMIT $7";

/// At most `limit` of the scored applications `scored`, each with its candidate, whose
/// explanation was never stored and never paid for.
pub(crate) async fn unexplained(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    support: &EmbeddingSupport,
    unit: BusinessUnitId,
    scored: &[(Uuid, Uuid)],
    limit: i64,
    now: Timestamp,
) -> Result<Vec<Uuid>, DbError> {
    let ids: Vec<Uuid> = scored.iter().map(|(application, _)| *application).collect();
    let current = current_explanation_inputs(tx, keys, support, unit, &ids).await?;
    let mut applications = Vec::with_capacity(current.len());
    let mut hashes = Vec::with_capacity(current.len());
    let mut candidates = Vec::with_capacity(current.len());
    for &(application, candidate) in scored {
        if let Some(input) = current.get(&application) {
            applications.push(application);
            hashes.push(input.input_hash.to_vec());
            candidates.push(candidate);
        }
    }
    if applications.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_scalar(&tenant_sql(UNEXPLAINED))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(&applications)
        .bind(&hashes)
        .bind(&candidates)
        .bind(now.as_microsecond() as f64)
        .bind(limit)
        .fetch_all(tx.conn())
        .await?)
}

const EXPLAINED_BY: &str = "\
SELECT provider, model FROM ai_scoring_audit_logs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

/// The explanation of an application, as a read shows it. The statements and quotes are
/// candidate PII.
#[derive(Clone)]
pub struct Explanation {
    pub status: ExplanationStatus,
    pub items: Vec<ExplanationItem>,
    pub downgraded_count: u32,
    pub generated_at: Option<Timestamp>,
    pub provider: Option<String>,
    pub model: Option<String>,
}

impl Explanation {
    fn without_content(status: ExplanationStatus) -> Self {
        Self {
            status,
            items: Vec::new(),
            downgraded_count: 0,
            generated_at: None,
            provider: None,
            model: None,
        }
    }
}

/// The explanation of the application's current inputs, under the active grant (§§7.7, 7.9).
/// With none stored, a scored application's is `pending`, or `failed` when its call ended with no
/// result. A stale one is never returned. Call it in the transaction of [`detail`], whose
/// candidate lock keeps one grant for both, and give it the `scored` evaluation that call returned.
#[allow(clippy::too_many_arguments)]
pub async fn explanation(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    support: &EmbeddingSupport,
    unit: BusinessUnitId,
    application: Uuid,
    standing: Standing,
    scored: Option<&Scored>,
    now: Timestamp,
) -> Result<Option<Explanation>, DbError> {
    let Some(subject) = subjects(tx, keys, unit, &[application], now).await?.pop() else {
        return Ok(None);
    };
    let Some((parse, _)) = subject.eligible() else {
        return Ok(None);
    };
    // A parse published since the scores were read: the reader reads again, and never sees one
    // parse's quotes beside another's ID.
    if scored.is_some_and(|scored| scored.resume_parse_id != parse) {
        return Ok(Some(Explanation::without_content(
            ExplanationStatus::Pending,
        )));
    }
    let Some(current) = current_explanation_input(tx, keys, support, unit, application).await?
    else {
        return Ok(None);
    };
    if current.resume_parse_id != parse {
        return Ok(None);
    }
    let organization = tx.organization_id().as_uuid();
    if let Some(stored) =
        current_explanation(tx, unit, application, &current.input_hash, now).await?
    {
        let by = match stored.ai_audit_entry_id {
            Some(entry) => {
                sqlx::query(&tenant_sql(EXPLAINED_BY))
                    .bind(organization)
                    .bind(unit.as_uuid())
                    .bind(entry)
                    .fetch_optional(tx.conn())
                    .await?
            }
            None => None,
        };
        return Ok(Some(Explanation {
            status: stored.status,
            items: stored.items,
            downgraded_count: stored.downgraded_count,
            generated_at: stored.completed_at,
            provider: by.as_ref().map(|row| row.try_get("provider")).transpose()?,
            model: by.as_ref().map(|row| row.try_get("model")).transpose()?,
        }));
    }
    if !matches!(standing, Standing::Scored { .. }) {
        return Ok(None);
    }
    let failed: bool = sqlx::query_scalar(&tenant_sql(EXPLANATION_FAILED))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(subject.candidate)
        .bind(application)
        .bind(hex::encode(current.input_hash))
        .fetch_one(tx.conn())
        .await?;
    // With a key that cannot be used nothing asks, so nothing is pending.
    if !failed && matches!(support, EmbeddingSupport::Unusable(_)) {
        return Ok(None);
    }
    Ok(Some(Explanation::without_content(if failed {
        ExplanationStatus::Failed
    } else {
        ExplanationStatus::Pending
    })))
}

#[cfg(test)]
mod tests;

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;
    use crate::fit::MatchSettings;

    #[test]
    fn the_inputs_digest_is_fixed() {
        let job = JobFacts {
            open: true,
            criteria: Vec::new(),
            criteria_digest: [5; 32],
            settings: MatchSettings::default(),
            settings_version: 7,
        };
        assert_eq!(
            inputs_digest(
                Uuid::from_u128(1),
                Uuid::from_u128(2),
                &job,
                &EmbeddingSupport::NotConfigured
            ),
            "93a5457da99b79c6d9fb68df5bb57a42c2e8aef85151d688ff2f5e5a77ac7948"
        );
    }
}
