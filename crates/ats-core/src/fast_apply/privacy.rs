//! The candidate data registry's claim on the Fast Apply tables (career-site-and-fast-apply
//! §§5.5, 5.7).
//!
//! An export lists a submission, its resume, and that resume's link only when the submission was
//! confirmed under a key the candidate still holds, and says how many it left out. It carries no
//! other candidate's ID, no digest, and no sign of which answer disqualifies. Erasure removes all
//! of the candidate's rows, and the unconfirmed submissions made under their current email.

use futures_util::future::BoxFuture;
use jiff::Timestamp;
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::confirmation::GRANTED_AT;
use super::{ContactKeyKind, KnockoutAnswer, dispose, intake};
use crate::db::DbError;
use crate::privacy::ExportAudience;
use crate::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportSection, PrivacyError,
};
use crate::repo::{self, tenant_sql};
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

pub(crate) const PROVIDER: FastApply = FastApply;

pub(crate) struct FastApply;

const SUBMISSIONS: &str = "\
SELECT s.id, s.reference, j.title, s.contact_key_kind, s.contact_key_digest,
       s.submitted_contact::text AS submitted_contact,
       s.knockout_answers::text AS knockout_answers,
       s.privacy_notice::text AS privacy_notice,
       s.confirmed_via,
       (extract(epoch FROM s.created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM s.confirmed_at) * 1000000)::bigint AS confirmed_at,
       d.object_key, d.size_bytes, d.kind AS document_kind
FROM application_submissions s
JOIN jobs j ON j.organization_id = s.organization_id
    AND j.business_unit_id = s.business_unit_id AND j.id = s.job_id
LEFT JOIN candidate_documents d ON d.organization_id = s.organization_id AND d.id = s.document_id
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.candidate_id = $3
ORDER BY s.created_at, s.id";

/// The files no submission sent: a staff member or an API key uploaded them.
const UPLOADS: &str = "\
SELECT d.object_key, d.size_bytes, d.kind AS document_kind
FROM candidate_documents d
WHERE /*tenant*/d.organization_id = $1 AND d.business_unit_id = $2 AND d.candidate_id = $3
  AND d.channel IN ('staff_upload', 'api_upload')
ORDER BY d.created_at, d.id";

/// The files that came by email, each with the address it came under.
const MAILED: &str = "\
SELECT d.object_key, d.size_bytes, d.kind AS document_kind, d.sender_key_digest
FROM candidate_documents d
WHERE /*tenant*/d.organization_id = $1 AND d.business_unit_id = $2 AND d.candidate_id = $3
  AND d.channel = 'inbound_email'
ORDER BY d.created_at, d.id";

/// The unconfirmed submissions of the email and the candidate's own, locked in one ascending
/// order (ADR 0014 A11). Without an email, `$4` is null and only the own ones match.
const TO_ERASE: &str = "SELECT id,
    COALESCE(confirmed_at IS NULL AND contact_key_kind = 'email' AND contact_key_digest = $4,
        FALSE) AS unconfirmed
FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
  AND (candidate_id = $3
    OR (confirmed_at IS NULL AND contact_key_kind = 'email' AND contact_key_digest = $4))
ORDER BY id
FOR UPDATE";

const DELETE_SUBMISSIONS: &str = "DELETE FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";

const DELETE_DOCUMENTS: &str = "DELETE FROM candidate_documents
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
RETURNING object_key";

fn stored<T: serde::de::DeserializeOwned>(row: &PgRow, column: &str) -> Result<T, DbError> {
    let text: String = row.try_get(column)?;
    serde_json::from_str(&text)
        .map_err(|_| DbError::Query("a stored submission column does not parse".into()))
}

fn time(row: &PgRow, column: &str) -> Result<Option<String>, DbError> {
    Ok(row
        .try_get::<Option<i64>, _>(column)?
        .map(|at| repo::from_micros(at).to_string()))
}

/// Whether the submission was proven by a key the candidate still holds.
fn under_current_key(row: &PgRow, current: &CurrentKeys) -> Result<bool, DbError> {
    let kind: String = row.try_get("contact_key_kind")?;
    let digest: Vec<u8> = row.try_get("contact_key_digest")?;
    let held = match ContactKeyKind::parse(&kind) {
        Some(ContactKeyKind::Email) => current.email,
        Some(ContactKeyKind::Phone) => current.phone,
        None => None,
    };
    Ok(held.is_some_and(|held| held[..] == digest[..]))
}

async fn export(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    current: &CurrentKeys,
) -> Result<ExportSection, DbError> {
    let rows = sqlx::query(&tenant_sql(SUBMISSIONS))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.business_unit_id.as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    let mut submissions = Vec::new();
    let mut files = Vec::new();
    let mut omitted = 0_u64;
    for row in &rows {
        if !under_current_key(row, current)? {
            omitted += 1;
            continue;
        }
        let answers: Vec<KnockoutAnswer> = stored(row, "knockout_answers")?;
        let confirmed_at = time(row, "confirmed_at")?;
        let purposes = match row.try_get::<Option<i64>, _>("confirmed_at")? {
            Some(at) => granted_at(tx, candidate, at).await?,
            None => Vec::new(),
        };
        submissions.push(json!({
            "reference": row.try_get::<String, _>("reference")?,
            "job_title": row.try_get::<String, _>("title")?,
            "created_at": time(row, "created_at")?,
            "confirmed_at": confirmed_at,
            "confirmed_via": row.try_get::<Option<String>, _>("confirmed_via")?,
            "submitted_contact": stored::<Value>(row, "submitted_contact")?,
            "answers": answers
                .iter()
                .map(|answer| json!({ "question": answer.question, "answer": answer.answer }))
                .collect::<Vec<_>>(),
            "privacy_notice": stored::<Value>(row, "privacy_notice")?,
            "purposes": purposes,
        }));
        if let Some(object_key) = row.try_get::<Option<String>, _>("object_key")? {
            files.push(json!({
                "kind": row.try_get::<String, _>("document_kind")?,
                "size_bytes": row.try_get::<i64, _>("size_bytes")?,
                "submission_confirmed_at": confirmed_at,
                // Replaced by a signed URL once every provider has answered.
                "object_key": object_key,
            }));
        }
    }
    let uploads = sqlx::query(&tenant_sql(UPLOADS))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.business_unit_id.as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    for row in &uploads {
        files.push(json!({
            "kind": row.try_get::<String, _>("document_kind")?,
            "size_bytes": row.try_get::<i64, _>("size_bytes")?,
            "submission_confirmed_at": Value::Null,
            // Replaced by a signed URL once every provider has answered.
            "object_key": row.try_get::<String, _>("object_key")?,
        }));
    }
    let mailed = sqlx::query(&tenant_sql(MAILED))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.business_unit_id.as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    let mut withheld = 0_u64;
    for row in &mailed {
        // Decided for each row by its own address, before its object is ever signed, also when
        // another row holds the same object.
        let digest: Vec<u8> = row.try_get("sender_key_digest")?;
        if !current.email.is_some_and(|held| held[..] == digest[..]) {
            withheld += 1;
            continue;
        }
        files.push(json!({
            "kind": row.try_get::<String, _>("document_kind")?,
            "size_bytes": row.try_get::<i64, _>("size_bytes")?,
            "submission_confirmed_at": Value::Null,
            // Replaced by a signed URL once every provider has answered.
            "object_key": row.try_get::<String, _>("object_key")?,
        }));
    }
    let omitted: Vec<Value> = [
        ("application_submissions", omitted),
        ("candidate_documents", withheld),
    ]
    .into_iter()
    .filter(|(_, count)| *count > 0)
    .map(|(section, count)| {
        json!({
            "section": section,
            "count": count,
            "reason": "confirmed_under_previous_address",
        })
    })
    .collect();
    Ok(ExportSection::from_iter([
        ("application_submissions".into(), json!(submissions)),
        ("files".into(), json!(files)),
        ("omitted".into(), Value::Array(omitted)),
    ]))
}

/// The purposes the confirmation at `confirmed_at` granted, from the ledger rows it wrote.
async fn granted_at(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    confirmed_at: i64,
) -> Result<Vec<String>, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(GRANTED_AT))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.candidate_id.as_uuid())
        .bind(confirmed_at)
        .fetch_all(tx.conn())
        .await?)
}

/// Unconfirmed submissions under the current email, then everything of the candidate's own.
async fn erase(
    tx: &mut TenantTx,
    candidate: &CandidateRef,
    current: &CurrentKeys,
    now: Timestamp,
) -> Result<Vec<ObjectKey>, DbError> {
    let organization = tx.organization_id().as_uuid();
    let unit = candidate.business_unit_id.as_uuid();
    if let Some(email) = current.email {
        // Intake that commits after this lock makes a new submission (ADR 0014 A1).
        intake::lock_cutoff(tx, ContactKeyKind::Email, &email).await?;
    }
    let rows = sqlx::query(&tenant_sql(TO_ERASE))
        .bind(organization)
        .bind(unit)
        .bind(candidate.candidate_id.as_uuid())
        .bind(current.email.as_ref().map(|email| &email[..]))
        .fetch_all(tx.conn())
        .await?;
    for row in &rows {
        let id: Uuid = row.try_get("id")?;
        if row.try_get("unconfirmed")? {
            dispose::unconfirmed(tx, id, now).await?;
        } else {
            dispose::credentials(tx, id).await?;
        }
    }
    sqlx::query(&tenant_sql(DELETE_SUBMISSIONS))
        .bind(organization)
        .bind(unit)
        .bind(candidate.candidate_id.as_uuid())
        .execute(tx.conn())
        .await?;
    let keys: Vec<String> = sqlx::query_scalar(&tenant_sql(DELETE_DOCUMENTS))
        .bind(organization)
        .bind(unit)
        .bind(candidate.candidate_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    keys.iter()
        .map(|key| {
            ObjectKey::parse(key)
                .map_err(|_| DbError::Query("a document has an invalid object key".into()))
        })
        .collect()
}

impl CandidateDataProvider for FastApply {
    fn tables(&self) -> &'static [&'static str] {
        &["candidate_documents", "application_submissions"]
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
        current: &'a CurrentKeys,
    ) -> BoxFuture<'a, Result<Vec<ObjectKey>, PrivacyError>> {
        Box::pin(async move { Ok(erase(tx, candidate, current, candidate.at).await?) })
    }
}
