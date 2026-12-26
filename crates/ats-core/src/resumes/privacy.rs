//! The candidate data registry's claim on the parsing and matching tables. Erasure deletes the
//! parses, embeddings, evaluations, explanations and inbound email receipts; export gives each
//! parse's profile and warnings, each score, each explanation and each receipt. Embeddings are not
//! exported: they are numbers derived from the skills the profile already lists. The stored ranking
//! state is not exported: it holds copies of exported data only.
//!
//! An export leaves out, and counts, every parse and score of a document that came under an address the
//! candidate no longer holds. What a consent covers is given only under the grant active now,
//! also before the purge has run (resume matching spec §§4, 7.11).

use std::collections::HashSet;

use crate::ids::BusinessUnitId;
use crate::ids::CandidateId;
use futures_util::future::BoxFuture;
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::candidates::identity::ProofKind;
use crate::db::DbError;
use crate::fit::CriterionDetail;
use crate::jobs::Requirements;
use crate::privacy::ExportAudience;
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::{self, tenant_sql};
use crate::resumes::ParsedProfile;
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

pub(crate) const PROVIDER: ResumeMatching = ResumeMatching;

pub(crate) struct ResumeMatching;

/// In order: the applications stop referring to a document, which the providers after this one
/// delete and no foreign key action releases; then the rows that refer to a parse, then the parses.
const ERASE: [&str; 9] = [
    "DELETE FROM inbound_email_receipts
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    "UPDATE applications SET resume_document_id = NULL
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
       AND resume_document_id IS NOT NULL",
    "DELETE FROM ai_fit_call_claims
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    "DELETE FROM fit_explanations
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    // The applications stay, so no cascade removes their recovery attempts.
    "DELETE FROM job_rescore_recovery_attempts t
     WHERE /*tenant*/t.organization_id = $1 AND t.business_unit_id = $2
       AND t.application_id IN (SELECT a.id FROM applications a
         WHERE a.organization_id = $1 AND a.business_unit_id = $2 AND a.candidate_id = $3)",
    "DELETE FROM application_fit_evaluations
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    "DELETE FROM candidate_skill_embeddings
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    "DELETE FROM resume_parses
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    // Last: the deletes above write blank rows, and so does the anonymization that follows.
    "DELETE FROM application_ranking_states
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
];

/// Each parse with the address its document came under, and whether what it stores under a
/// consent is of the grant active at `$4`.
const PARSES: &str = "\
SELECT p.status, p.extractor, to_char(p.received_on, 'YYYY-MM-DD') AS received_on,
    p.parsed_profile_json::text AS profile, p.authenticity_warnings::text AS warnings,
    p.hidden_text_removed,
    talvoro_consent_active(p.organization_id, p.business_unit_id, p.candidate_id, 'ai_scoring',
        p.consent_grant_id, to_timestamp($4::float8 / 1000000)) AS consented,
    d.channel, d.sender_key_digest, s.contact_key_kind, s.contact_key_digest
FROM resume_parses p
JOIN candidate_documents d
  ON d.organization_id = p.organization_id AND d.business_unit_id = p.business_unit_id
  AND d.id = p.document_id
LEFT JOIN application_submissions s
  ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
  AND s.document_id = d.id
WHERE /*tenant*/p.organization_id = $1 AND p.business_unit_id = $2 AND p.candidate_id = $3
ORDER BY p.created_at, p.id";

/// A receipt says nothing of the message but where it went and what the relay reported. It names
/// only the documents still stored under the address `$4`, the current email's digest: with no
/// current email it names none.
const RECEIPTS: &str = "\
SELECT r.id, r.job_id, r.candidate_created,
    ARRAY(SELECT d.id FROM candidate_documents d
          WHERE d.organization_id = r.organization_id AND d.business_unit_id = r.business_unit_id
            AND d.candidate_id = r.candidate_id AND d.id = ANY(r.document_ids)
            AND d.sender_key_digest = $4
          ORDER BY array_position(r.document_ids, d.id)) AS document_ids,
    r.sender_authentication::text AS sender_authentication,
    (extract(epoch FROM r.created_at) * 1000000)::bigint AS created_at
FROM inbound_email_receipts r
WHERE /*tenant*/r.organization_id = $1 AND r.business_unit_id = $2 AND r.candidate_id = $3
ORDER BY r.created_at, r.id";

/// Each succeeded explanation with the address its parse's document came under, and whether it
/// is of the grant active at `$4`.
const EXPLANATIONS: &str = "\
SELECT e.application_id, e.items::text AS items, e.downgraded_count,
    to_char(e.completed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS generated_at,
    talvoro_consent_active(e.organization_id, e.business_unit_id, e.candidate_id, 'ai_scoring',
        e.consent_grant_id, to_timestamp($4::float8 / 1000000)) AS consented,
    d.channel, d.sender_key_digest, s.contact_key_kind, s.contact_key_digest
FROM fit_explanations e
JOIN resume_parses p ON p.organization_id = e.organization_id AND p.id = e.resume_parse_id
JOIN candidate_documents d
  ON d.organization_id = p.organization_id AND d.business_unit_id = p.business_unit_id
  AND d.id = p.document_id
LEFT JOIN application_submissions s
  ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
  AND s.document_id = d.id
WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2 AND e.candidate_id = $3
  AND e.status = 'succeeded'
ORDER BY e.created_at, e.id";

/// The explanations of the export, and the applications that have one a previous address
/// withholds: they are counted in the evaluations' section. One of a grant no longer active is
/// absent, also before the purge has run.
async fn export_explanations(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    current: &CurrentKeys,
) -> Result<(Vec<Value>, HashSet<Uuid>), DbError> {
    let rows = sqlx::query(&tenant_sql(EXPLANATIONS))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.business_unit_id.as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .bind(candidate.at.as_microsecond() as f64)
        .fetch_all(tx.conn())
        .await?;
    let mut explanations = Vec::new();
    let mut withheld = HashSet::new();
    for row in &rows {
        if !under_current_key(row, current)? {
            withheld.insert(row.try_get::<Uuid, _>("application_id")?);
        } else if row.try_get("consented")? {
            explanations.push(json!({
                "application_id": row.try_get::<Uuid, _>("application_id")?,
                "items": json_column(row, "items")?,
                "downgraded_count": row.try_get::<i32, _>("downgraded_count")?,
                "generated_at": row.try_get::<&str, _>("generated_at")?,
            }));
        }
    }
    Ok((explanations, withheld))
}

/// The applications whose stored explanation cites a document that came under an address the
/// candidate no longer holds.
pub(crate) async fn previous_address_explanations(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    current: &CurrentKeys,
    now: Timestamp,
) -> Result<HashSet<Uuid>, DbError> {
    let rows = sqlx::query(&tenant_sql(EXPLANATIONS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(now.as_microsecond() as f64)
        .fetch_all(tx.conn())
        .await?;
    let mut applications = HashSet::new();
    for row in &rows {
        if !under_current_key(row, current)? {
            applications.insert(row.try_get("application_id")?);
        }
    }
    Ok(applications)
}

/// The AI audit entries of the candidate's parses, with the address each parse's document came
/// under.
const PARSE_ENTRIES: &str = "\
SELECT f.ai_audit_entry_id, d.channel, d.sender_key_digest, s.contact_key_kind,
    s.contact_key_digest
FROM ai_call_finalizations f
JOIN resume_parses p ON p.organization_id = f.organization_id AND p.id = f.subject_id
JOIN candidate_documents d
  ON d.organization_id = p.organization_id AND d.business_unit_id = p.business_unit_id
  AND d.id = p.document_id
LEFT JOIN application_submissions s
  ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
  AND s.document_id = d.id
WHERE /*tenant*/f.organization_id = $1 AND p.business_unit_id = $2 AND p.candidate_id = $3
  AND f.subject_kind = 'resume_parse' AND f.ai_audit_entry_id = ANY($4)";

/// The AI audit entries of the candidate's scores and explanations (`fit.score`, `fit.explain`),
/// which name their parse in the erasable payload: a score from stored vectors has no
/// finalization row (resume matching spec A6).
pub(crate) const SCORE_ENTRIES: &str = "\
SELECT y.entry_id AS ai_audit_entry_id, d.channel, d.sender_key_digest, s.contact_key_kind,
    s.contact_key_digest
FROM ai_audit_payloads y
JOIN resume_parses p
  ON p.organization_id = y.organization_id AND p.id::text = y.outcome::jsonb ->> 'resume_parse_id'
JOIN candidate_documents d
  ON d.organization_id = p.organization_id AND d.business_unit_id = p.business_unit_id
  AND d.id = p.document_id
LEFT JOIN application_submissions s
  ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
  AND s.document_id = d.id
WHERE /*tenant*/y.organization_id = $1 AND y.business_unit_id = $2 AND y.candidate_id = $3
  AND p.candidate_id = y.candidate_id AND y.entry_id = ANY($4)";

/// Those of `page` that an export leaves out: what a parse found in a document that came under an
/// address the candidate no longer holds.
pub(crate) async fn previous_address_entries(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    current: &CurrentKeys,
    page: &[Uuid],
) -> Result<HashSet<Uuid>, DbError> {
    let mut entries = HashSet::new();
    for sql in [PARSE_ENTRIES, SCORE_ENTRIES] {
        let rows = sqlx::query(&tenant_sql(sql))
            .bind(tx.organization_id().as_uuid())
            .bind(candidate.business_unit_id.as_uuid())
            .bind(candidate.candidate_id.as_uuid())
            .bind(page)
            .fetch_all(tx.conn())
            .await?;
        for row in &rows {
            if !under_current_key(row, current)? {
                entries.insert(row.try_get("ai_audit_entry_id")?);
            }
        }
    }
    Ok(entries)
}

/// The review and dispute requests of one candidate, with what decides whether they read them.
const REVIEW_REQUESTS: &str = "\
SELECT id, ai_audit_entry_id, requested_by, proof_kind, proof_key_digest
FROM privacy_requests
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND kind IN ('human_review', 'dispute')";

/// The review and dispute requests that neither the candidate nor their export reads: those on
/// an entry of [`previous_address_entries`], and those filed in the portal by a session that
/// proved a key the candidate no longer holds, or that stored none. Staff read all of them.
pub(crate) async fn withheld_requests(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    current: &CurrentKeys,
) -> Result<HashSet<Uuid>, DbError> {
    let rows = sqlx::query(&tenant_sql(REVIEW_REQUESTS))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.business_unit_id.as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    let named = rows
        .iter()
        .map(|row| row.try_get::<Option<Uuid>, _>("ai_audit_entry_id"))
        .collect::<Result<Vec<_>, _>>()?;
    let named: Vec<Uuid> = named.into_iter().flatten().collect();
    let entries = previous_address_entries(tx, candidate, current, &named).await?;
    let mut requests = HashSet::new();
    for row in &rows {
        let on_previous = row
            .try_get::<Option<Uuid>, _>("ai_audit_entry_id")?
            .is_some_and(|entry| entries.contains(&entry));
        let kind = match row.try_get::<Option<&str>, _>("proof_kind")? {
            Some("email") => Some(ProofKind::Email),
            Some("phone") => Some(ProofKind::Phone),
            _ => None,
        };
        let digest: Option<Vec<u8>> = row.try_get("proof_key_digest")?;
        // Staff record a request for the person they checked, whatever keys it arrived by.
        let filed_under_previous = row.try_get::<&str, _>("requested_by")? == "candidate"
            && !kind
                .zip(digest)
                .is_some_and(|(kind, digest)| holds(current, kind, &digest));
        if on_previous || filed_under_previous {
            requests.insert(row.try_get("id")?);
        }
    }
    Ok(requests)
}

/// Whether the candidate still holds the key of `kind` with `digest`.
fn holds(current: &CurrentKeys, kind: ProofKind, digest: &[u8]) -> bool {
    current
        .of_kind(kind)
        .is_some_and(|held| held[..] == digest[..])
}

/// What an export counts in `omitted` for entries it leaves out of `section`.
pub(crate) fn omission(section: &str, count: u64) -> Value {
    json!({
        "section": section,
        "count": count,
        "reason": "confirmed_under_previous_address",
    })
}

/// Each stored score with the address its parse's document came under, whether its consent is
/// the grant active at `$4`, and what it names.
const EVALUATIONS: &str = "\
SELECT e.application_id, e.job_id, e.score_halves, e.tier, e.overall_skill_sim,
    e.recent_skill_sim, e.seniority_fit, e.criteria_details::text AS details,
    (extract(epoch FROM e.evaluated_at) * 1000000)::bigint AS evaluated_at,
    j.requirements_json::text AS requirements, p.parsed_profile_json::text AS profile,
    talvoro_consent_active(e.organization_id, e.business_unit_id, e.candidate_id, 'ai_scoring',
        e.consent_grant_id, to_timestamp($4::float8 / 1000000)) AS consented,
    d.channel, d.sender_key_digest, s.contact_key_kind, s.contact_key_digest
FROM application_fit_evaluations e
JOIN jobs j
  ON j.organization_id = e.organization_id AND j.business_unit_id = e.business_unit_id
  AND j.id = e.job_id
JOIN resume_parses p ON p.organization_id = e.organization_id AND p.id = e.resume_parse_id
JOIN candidate_documents d
  ON d.organization_id = p.organization_id AND d.business_unit_id = p.business_unit_id
  AND d.id = p.document_id
LEFT JOIN application_submissions s
  ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
  AND s.document_id = d.id
WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2 AND e.candidate_id = $3
ORDER BY e.application_id";

/// The scores of the export, and the applications whose score a previous address withholds. A
/// score of a grant no longer active is absent, also before the purge has run.
async fn export_evaluations(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    current: &CurrentKeys,
) -> Result<(Vec<Value>, HashSet<Uuid>), DbError> {
    let rows = sqlx::query(&tenant_sql(EVALUATIONS))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.business_unit_id.as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .bind(candidate.at.as_microsecond() as f64)
        .fetch_all(tx.conn())
        .await?;
    let mut evaluations = Vec::new();
    let mut withheld = HashSet::new();
    for row in &rows {
        if !under_current_key(row, current)? {
            withheld.insert(row.try_get::<Uuid, _>("application_id")?);
            continue;
        }
        if !row.try_get::<bool, _>("consented")? {
            continue;
        }
        let details: Vec<CriterionDetail> = typed_column(row, "details")?;
        let requirements: Requirements = typed_column(row, "requirements")?;
        let profile: ParsedProfile = typed_column(row, "profile")?;
        let skill = |index: Option<u16>| {
            index.and_then(|index| Some(profile.skills.get(usize::from(index))?.name.as_str()))
        };
        let criteria: Vec<Value> = details
            .iter()
            .map(|detail| {
                let name = requirements
                    .criteria
                    .iter()
                    .find(|criterion| criterion.id == detail.criterion_id)
                    .map(|criterion| criterion.name.as_str());
                json!({
                    "criterion_id": detail.criterion_id,
                    "name": name,
                    "similarity": detail.similarity,
                    "best_skill": skill(detail.best_skill_index),
                    "best_recent_skill": skill(detail.best_recent_skill_index),
                    "months_since_used": detail.months_since_used,
                    "recency_factor": detail.recency_factor,
                })
            })
            .collect();
        evaluations.push(json!({
            "application_id": row.try_get::<Uuid, _>("application_id")?,
            "job_id": row.try_get::<Uuid, _>("job_id")?,
            "score_100": row.try_get::<i32, _>("score_halves")? * 10,
            "tier": row.try_get::<&str, _>("tier")?,
            "overall_skill_sim": row.try_get::<i32, _>("overall_skill_sim")?,
            "recent_skill_sim": row.try_get::<i32, _>("recent_skill_sim")?,
            "seniority_fit": row.try_get::<Option<i32>, _>("seniority_fit")?,
            "criteria": criteria,
            "evaluated_at": repo::from_micros(row.try_get("evaluated_at")?).to_string(),
        }));
    }
    Ok((evaluations, withheld))
}

fn typed_column<T: DeserializeOwned>(row: &PgRow, column: &str) -> Result<T, DbError> {
    serde_json::from_str(row.try_get(column)?)
        .map_err(|_| DbError::Query("a stored resume column does not parse".into()))
}

async fn receipts(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    current: &CurrentKeys,
) -> Result<Value, DbError> {
    let rows = sqlx::query(&tenant_sql(RECEIPTS))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.business_unit_id.as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .bind(
            current
                .of_kind(ProofKind::Email)
                .map(|digest| digest.to_vec()),
        )
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok(json!({
                "id": row.try_get::<Uuid, _>("id")?,
                "job_id": row.try_get::<Option<Uuid>, _>("job_id")?,
                "candidate_created": row.try_get::<bool, _>("candidate_created")?,
                "created_at": repo::from_micros(row.try_get("created_at")?).to_string(),
                "sender_authentication": json_column(row, "sender_authentication")?,
                "document_ids": row.try_get::<Vec<Uuid>, _>("document_ids")?,
            }))
        })
        .collect::<Result<_, DbError>>()
        .map(Value::Array)
}

/// Whether the document a parse read came under a key the candidate still holds. A staff or API
/// upload carries no address.
fn under_current_key(row: &PgRow, current: &CurrentKeys) -> Result<bool, DbError> {
    let (kind, digest): (ProofKind, Option<Vec<u8>>) = match row.try_get::<&str, _>("channel")? {
        "fast_apply" => {
            let kind = match row.try_get::<Option<&str>, _>("contact_key_kind")? {
                Some("phone") => ProofKind::Phone,
                _ => ProofKind::Email,
            };
            (kind, row.try_get("contact_key_digest")?)
        }
        "inbound_email" => (ProofKind::Email, row.try_get("sender_key_digest")?),
        _ => return Ok(true),
    };
    Ok(digest.is_some_and(|digest| holds(current, kind, &digest)))
}

fn json_column(row: &PgRow, column: &str) -> Result<Value, DbError> {
    row.try_get::<Option<String>, _>(column)?
        .map_or(Ok(Value::Null), |text| {
            serde_json::from_str(&text)
                .map_err(|_| DbError::Query("a stored resume column does not parse".into()))
        })
}

async fn export(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    current: &CurrentKeys,
) -> Result<ExportSection, DbError> {
    let rows = sqlx::query(&tenant_sql(PARSES))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.business_unit_id.as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .bind(candidate.at.as_microsecond() as f64)
        .fetch_all(tx.conn())
        .await?;
    let mut parses = Vec::new();
    let mut omitted = 0_u64;
    for row in &rows {
        if !under_current_key(row, current)? {
            omitted += 1;
            continue;
        }
        let consented: bool = row.try_get("consented")?;
        let mut warnings = json_column(row, "warnings")?;
        // The warnings of a photo's text are AI-derived with their excerpts.
        if !consented && row.try_get::<&str, _>("extractor")? == "vision_ocr" {
            for warning in warnings.as_array_mut().into_iter().flatten() {
                for member in ["excerpt", "start", "end"] {
                    warning[member] = Value::Null;
                }
            }
        }
        parses.push(json!({
            "status": row.try_get::<&str, _>("status")?,
            "received_on": row.try_get::<&str, _>("received_on")?,
            "profile": if consented { json_column(row, "profile")? } else { Value::Null },
            "warnings": warnings,
            "hidden_text_removed": row.try_get::<i32, _>("hidden_text_removed")?,
        }));
    }
    let (evaluations, mut withheld) = export_evaluations(tx, candidate, current).await?;
    let (explanations, unexplained) = export_explanations(tx, candidate, current).await?;
    // An evaluation and its explanation count once, by their application.
    withheld.extend(unexplained);
    let omitted: Vec<Value> = [
        ("resume_parses", omitted),
        ("application_fit_evaluations", withheld.len() as u64),
    ]
    .into_iter()
    .filter(|&(_, count)| count > 0)
    .map(|(section, count)| omission(section, count))
    .collect();
    Ok(ExportSection::from_iter([
        ("resume_parses".into(), Value::Array(parses)),
        (
            "application_fit_evaluations".into(),
            Value::Array(evaluations),
        ),
        ("fit_explanations".into(), Value::Array(explanations)),
        (
            "inbound_email_receipts".into(),
            receipts(tx, candidate, current).await?,
        ),
        ("omitted".into(), Value::Array(omitted)),
    ]))
}

impl CandidateDataProvider for ResumeMatching {
    fn tables(&self) -> &'static [&'static str] {
        &[
            "resume_parses",
            "candidate_skill_embeddings",
            "application_fit_evaluations",
            "job_rescore_recovery_attempts",
            "application_ranking_states",
            "fit_explanations",
            "ai_fit_call_claims",
            "inbound_email_receipts",
        ]
    }

    fn export<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _audience: &'a ExportAudience,
        current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<ExportSection, PrivacyError>> {
        Box::pin(async move { Ok(export(tx, candidate, current).await?) })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            for statement in ERASE {
                sqlx::query(&tenant_sql(statement))
                    .bind(tx.organization_id().as_uuid())
                    .bind(candidate.business_unit_id.as_uuid())
                    .bind(candidate.candidate_id.as_uuid())
                    .execute(tx.conn())
                    .await
                    .map_err(DbError::from)?;
            }
            Ok(Vec::new())
        })
    }
}
