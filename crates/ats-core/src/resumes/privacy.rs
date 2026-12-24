//! The candidate data registry's claim on the parsing and matching tables. Erasure deletes the
//! parses, embeddings, evaluations and explanations; export gives each parse's profile and
//! warnings and each explanation. The export
//! of evaluations and embeddings, and everything about inbound email receipts, come with the slices
//! that write them. Until then they fail closed: a candidate with such a row gets an error, never
//! an export or erasure that silently skips it.
//!
//! An export leaves out, and counts, every parse of a document that came under an address the
//! candidate no longer holds. What a consent covers is given only under the grant active now,
//! also before the purge has run (resume matching spec §§4, 7.11).

use std::collections::HashSet;

use crate::ids::BusinessUnitId;
use crate::ids::CandidateId;
use futures_util::future::BoxFuture;
use jiff::Timestamp;
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::candidates::identity::ProofKind;
use crate::db::DbError;
use crate::privacy::ExportAudience;
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::tenant_sql;
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

pub(crate) const PROVIDER: ResumeMatching = ResumeMatching;

pub(crate) struct ResumeMatching;

/// In order: the applications stop referring to a document, which the providers after this one
/// delete and no foreign key action releases; then the rows that refer to a parse, then the parses.
const ERASE: [&str; 5] = [
    "UPDATE applications SET resume_document_id = NULL
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
       AND resume_document_id IS NOT NULL",
    "DELETE FROM fit_explanations
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    "DELETE FROM application_fit_evaluations
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    "DELETE FROM candidate_skill_embeddings
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    "DELETE FROM resume_parses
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

/// The explanations of the export, and how many applications have one that a previous address
/// withholds: an evaluation and its explanation count once, in the evaluations' section. One of a grant no
/// longer active is absent, also before the purge has run.
async fn export_explanations(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    current: &CurrentKeys,
) -> Result<(Vec<Value>, u64), DbError> {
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
    Ok((explanations, withheld.len() as u64))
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
  AND f.subject_kind = 'resume_parse' AND f.ai_audit_entry_id IS NOT NULL";

/// The AI audit entries an export leaves out: what a parse found in a document that came under an
/// address the candidate no longer holds.
pub(crate) async fn previous_address_entries(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    current: &CurrentKeys,
) -> Result<HashSet<Uuid>, DbError> {
    let rows = sqlx::query(&tenant_sql(PARSE_ENTRIES))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.business_unit_id.as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    let mut entries = HashSet::new();
    for row in &rows {
        if !under_current_key(row, current)? {
            entries.insert(row.try_get("ai_audit_entry_id")?);
        }
    }
    Ok(entries)
}

/// What an export counts in `omitted` for entries it leaves out of `section`.
pub(crate) fn omission(section: &str, count: u64) -> Value {
    json!({
        "section": section,
        "count": count,
        "reason": "confirmed_under_previous_address",
    })
}

async fn refuse_rows(tx: &mut TenantTx, candidate: &CandidateRef) -> Result<(), PrivacyError> {
    let held: bool = sqlx::query_scalar(&tenant_sql(
        "SELECT EXISTS (SELECT 1 FROM candidate_skill_embeddings
                        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
                          AND candidate_id = $3)
             OR EXISTS (SELECT 1 FROM application_fit_evaluations
                        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
                          AND candidate_id = $3)",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(candidate.business_unit_id.as_uuid())
    .bind(candidate.candidate_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(DbError::from)?;
    if held {
        return Err(DbError::Query("fit scores and embeddings have no export yet".into()).into());
    }
    refuse_receipts(tx, candidate).await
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
    Ok(current
        .of_kind(kind)
        .zip(digest)
        .is_some_and(|(held, stored)| held[..] == stored[..]))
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
    let (explanations, withheld) = export_explanations(tx, candidate, current).await?;
    let omitted: Vec<Value> = [
        ("resume_parses", omitted),
        ("application_fit_evaluations", withheld),
    ]
    .into_iter()
    .filter(|(_, count)| *count > 0)
    .map(|(section, count)| omission(section, count))
    .collect();
    Ok(ExportSection::from_iter([
        ("resume_parses".into(), Value::Array(parses)),
        ("fit_explanations".into(), Value::Array(explanations)),
        ("omitted".into(), Value::Array(omitted)),
    ]))
}

impl CandidateDataProvider for ResumeMatching {
    fn tables(&self) -> &'static [&'static str] {
        &[
            "resume_parses",
            "candidate_skill_embeddings",
            "application_fit_evaluations",
            "fit_explanations",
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
        Box::pin(async move {
            refuse_rows(tx, candidate).await?;
            Ok(export(tx, candidate, current).await?)
        })
    }

    fn erase<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        candidate: &'a CandidateRef,
        _current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move {
            refuse_receipts(tx, candidate).await?;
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

async fn refuse_receipts(tx: &mut TenantTx, candidate: &CandidateRef) -> Result<(), PrivacyError> {
    let held: bool = sqlx::query_scalar(&tenant_sql(
        "SELECT EXISTS (SELECT 1 FROM inbound_email_receipts
                        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
                          AND candidate_id = $3)",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(candidate.business_unit_id.as_uuid())
    .bind(candidate.candidate_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(DbError::from)?;
    if held {
        return Err(DbError::Query("inbound email receipts have no erasure yet".into()).into());
    }
    Ok(())
}
