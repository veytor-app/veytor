//! What staff read and write about resumes (resume matching spec §§5.1, 5.1a, 7.1). Every
//! function works in the caller's transaction. Nothing here is masked: the caller masks.
//!
//! Warnings of a photo's text are AI-derived (§4): they, their codes and every badge made from
//! them show only under the grant that is active now.

use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::hooks::Hooks;
use super::location::under_current_key;
use super::{
    AuthenticityWarning, DocumentChannel, Extractor, PageSpan, ParseFailureCode, ParseStatus,
    ParsedProfile, ReviewStatus,
};
use crate::candidates::identity::DigestKeys;
use crate::db::DbError;
use crate::fast_apply::{DocumentContentKind, DocumentKind};
use crate::ids::{BusinessUnitId, CandidateDocumentId, CandidateId};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

/// One document of a candidate. The file name and the sender are candidate PII.
pub struct Document {
    pub id: CandidateDocumentId,
    pub kind: DocumentKind,
    pub content_kind: DocumentContentKind,
    pub size_bytes: i64,
    pub file_name: Option<String>,
    pub application_id: Option<Uuid>,
    /// Set when Fast Apply sent the document.
    pub submission_id: Option<Uuid>,
    pub channel: DocumentChannel,
    pub review_status: ReviewStatus,
    /// The inbound relay's report, as stored. Set for an inbound email document only.
    pub sender_authentication: Option<String>,
    /// Who posted the message, as stored. Set for an inbound email document only.
    pub posted_by: Option<String>,
    /// The job the document's message asked for.
    pub requested_job: Option<RequestedJob>,
    pub created_at: Timestamp,
}

pub struct RequestedJob {
    pub id: Uuid,
    pub title: String,
}

const DOCUMENTS: &str = "SELECT d.id, d.kind, d.content_kind, d.size_bytes, d.file_name,
    d.application_id, d.channel, d.review_status, s.id AS submission_id,
    r.sender_authentication::text AS sender_authentication, r.created_by::text AS posted_by,
    j.id AS requested_job_id, j.title AS requested_job_title,
    (extract(epoch FROM d.created_at) * 1000000)::bigint AS created_at
FROM candidate_documents d
LEFT JOIN application_submissions s
  ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
  AND s.document_id = d.id
LEFT JOIN LATERAL (
    SELECT sender_authentication, created_by, job_id FROM inbound_email_receipts r
    WHERE d.channel = 'inbound_email' AND r.organization_id = d.organization_id
      AND r.business_unit_id = d.business_unit_id AND r.candidate_id = d.candidate_id
      AND d.id = ANY(r.document_ids)
    ORDER BY r.created_at, r.id LIMIT 1
) r ON true
LEFT JOIN jobs j
  ON j.organization_id = d.organization_id AND j.business_unit_id = d.business_unit_id
  AND j.id = r.job_id
WHERE /*tenant*/d.organization_id = $1 AND d.business_unit_id = $2 AND d.candidate_id = $3
  AND ($4::uuid IS NULL OR d.id = $4)
ORDER BY d.created_at DESC, d.id DESC";

fn named<T>(row: &PgRow, column: &str, parse: fn(&str) -> Option<T>) -> Result<T, DbError> {
    let value: String = row.try_get(column)?;
    parse(&value).ok_or_else(|| DbError::Query("an unknown stored name".into()))
}

fn json_column<T: serde::de::DeserializeOwned>(row: &PgRow, column: &str) -> Result<T, DbError> {
    let text: String = row.try_get(column)?;
    serde_json::from_str(&text)
        .map_err(|_| DbError::Query("a stored resume column does not parse".into()))
}

async fn read_documents(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    only: Option<CandidateDocumentId>,
) -> Result<Vec<Document>, DbError> {
    sqlx::query(&tenant_sql(DOCUMENTS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(only.map(CandidateDocumentId::as_uuid))
        .fetch_all(tx.conn())
        .await?
        .iter()
        .map(|row| {
            Ok(Document {
                id: CandidateDocumentId::from_uuid(row.try_get("id")?),
                kind: named(row, "kind", DocumentKind::parse)?,
                content_kind: named(row, "content_kind", DocumentContentKind::parse)?,
                size_bytes: row.try_get("size_bytes")?,
                file_name: row.try_get("file_name")?,
                application_id: row.try_get("application_id")?,
                submission_id: row.try_get("submission_id")?,
                channel: named(row, "channel", DocumentChannel::parse)?,
                review_status: named(row, "review_status", ReviewStatus::parse)?,
                sender_authentication: row.try_get("sender_authentication")?,
                posted_by: row.try_get("posted_by")?,
                requested_job: row
                    .try_get::<Option<Uuid>, _>("requested_job_id")?
                    .map(|id| {
                        Ok::<_, sqlx::Error>(RequestedJob {
                            id,
                            title: row.try_get("requested_job_title")?,
                        })
                    })
                    .transpose()?,
                created_at: from_micros(row.try_get("created_at")?),
            })
        })
        .collect()
}

/// The candidate's documents, newest first.
pub async fn documents(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Vec<Document>, DbError> {
    read_documents(tx, unit, candidate, None).await
}

/// A file a staff member or an API key uploads. Its object is already staged under the orphan
/// row `orphan_id`.
pub struct NewDocument<'a> {
    pub unit: BusinessUnitId,
    pub candidate: CandidateId,
    /// An application of the candidate.
    pub application: Option<Uuid>,
    pub channel: DocumentChannel,
    pub review_status: ReviewStatus,
    /// The proof digest of the address a mailed-in document came under, and of no other.
    pub sender_key_digest: Option<&'a [u8; 32]>,
    pub orphan_id: Uuid,
    pub object_key: &'a ObjectKey,
    pub content_kind: DocumentContentKind,
    pub size_bytes: i64,
    pub sha256: &'a str,
    pub file_name: Option<&'a str>,
}

#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    /// The sweep took the upload: nothing may reference it.
    #[error("the upload is no longer owned by this request")]
    Lost,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<sqlx::Error> for UploadError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error.into())
    }
}

const INSERT_DOCUMENT: &str = "INSERT INTO candidate_documents
    (id, organization_id, business_unit_id, candidate_id, application_id, kind, object_key,
     content_kind, size_bytes, sha256, file_name, channel, review_status, created_at,
     sender_key_digest)
VALUES ($4, $1, $2, $3, $5, 'resume', $6, $7, $8, $9, $10, $11, $12,
    to_timestamp($13::float8 / 1000000), $14)";

/// Takes the staged object over from its orphan row, stores the document, and inserts its parse
/// when it is eligible. The caller holds the candidate's row.
pub async fn add_document(
    tx: &mut TenantTx,
    hooks: Hooks<'_>,
    new: &NewDocument<'_>,
    now: Timestamp,
) -> Result<Document, UploadError> {
    let organization = tx.organization_id().as_uuid();
    let held: Option<Uuid> = sqlx::query_scalar(&tenant_sql(
        "SELECT id FROM upload_orphans
         WHERE /*tenant*/organization_id = $1 AND id = $2 FOR UPDATE",
    ))
    .bind(organization)
    .bind(new.orphan_id)
    .fetch_optional(tx.conn())
    .await?;
    if held.is_none() {
        return Err(UploadError::Lost);
    }
    let id = CandidateDocumentId::from_uuid(Uuid::new_v4());
    sqlx::query(INSERT_DOCUMENT)
        .bind(organization)
        .bind(new.unit.as_uuid())
        .bind(new.candidate.as_uuid())
        .bind(id.as_uuid())
        .bind(new.application)
        .bind(new.object_key.as_str())
        .bind(new.content_kind.as_str())
        .bind(new.size_bytes)
        .bind(new.sha256)
        .bind(new.file_name)
        .bind(new.channel.as_str())
        .bind(new.review_status.as_str())
        .bind(micros(now) as f64)
        .bind(new.sender_key_digest.map(|digest| &digest[..]))
        .execute(tx.conn())
        .await?;
    sqlx::query(&tenant_sql(
        "DELETE FROM upload_orphans WHERE /*tenant*/organization_id = $1 AND id = $2",
    ))
    .bind(organization)
    .bind(new.orphan_id)
    .execute(tx.conn())
    .await?;
    hooks
        .document_eligible(tx, new.unit, new.candidate, id.as_uuid(), now)
        .await?;
    read_documents(tx, new.unit, new.candidate, Some(id))
        .await?
        .pop()
        .ok_or_else(|| DbError::Query("the stored document is missing".into()).into())
}

/// One parse as staff read it. What needs the grant that is active now is already left out
/// without it: the profile, and for a photo the text and every warning.
pub struct Parse {
    pub id: Uuid,
    pub document_id: Uuid,
    pub status: ParseStatus,
    pub extractor: Extractor,
    pub failure_code: Option<ParseFailureCode>,
    pub source_text: Option<String>,
    pub pages: Vec<PageSpan>,
    pub warnings: Vec<AuthenticityWarning>,
    pub hidden_text_removed: i32,
    pub profile: Option<ParsedProfile>,
    /// `YYYY-MM-DD`.
    pub received_on: String,
    pub created_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

const PARSES: &str = "SELECT id, document_id, status, extractor, failure_code, source_text,
    page_map::text AS page_map, authenticity_warnings::text AS warnings, hidden_text_removed,
    parsed_profile_json::text AS profile, to_char(received_on, 'YYYY-MM-DD') AS received_on,
    talvoro_consent_active(organization_id, business_unit_id, candidate_id, 'ai_scoring',
        consent_grant_id, to_timestamp($5::float8 / 1000000)) AS consented,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM completed_at) * 1000000)::bigint AS completed_at
FROM resume_parses
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND ($4::uuid IS NULL OR id = $4)
ORDER BY created_at DESC, id DESC";

/// The candidate's parses, newest first; with `only`, that one.
pub async fn parses(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    only: Option<Uuid>,
    now: Timestamp,
) -> Result<Vec<Parse>, DbError> {
    sqlx::query(&tenant_sql(PARSES))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(only)
        .bind(micros(now) as f64)
        .fetch_all(tx.conn())
        .await?
        .iter()
        .map(|row| {
            let extractor = named(row, "extractor", Extractor::parse)?;
            let consented: bool = row.try_get("consented")?;
            let derived = extractor == Extractor::VisionOcr && !consented;
            let failure: Option<String> = row.try_get("failure_code")?;
            let profile: Option<String> = row.try_get("profile")?;
            Ok(Parse {
                id: row.try_get("id")?,
                document_id: row.try_get("document_id")?,
                status: named(row, "status", ParseStatus::parse)?,
                extractor,
                failure_code: failure
                    .map(|code| {
                        ParseFailureCode::parse(&code)
                            .ok_or_else(|| DbError::Query("an unknown stored name".into()))
                    })
                    .transpose()?,
                source_text: row
                    .try_get::<Option<String>, _>("source_text")?
                    .filter(|_| !derived),
                pages: if derived {
                    Vec::new()
                } else {
                    json_column(row, "page_map")?
                },
                warnings: if derived {
                    Vec::new()
                } else {
                    json_column(row, "warnings")?
                },
                hidden_text_removed: if derived {
                    0
                } else {
                    row.try_get("hidden_text_removed")?
                },
                profile: profile
                    .filter(|_| consented)
                    .map(|profile| {
                        serde_json::from_str(&profile).map_err(|_| {
                            DbError::Query("a stored resume column does not parse".into())
                        })
                    })
                    .transpose()?,
                received_on: row.try_get("received_on")?,
                created_at: from_micros(row.try_get("created_at")?),
                completed_at: row
                    .try_get::<Option<i64>, _>("completed_at")?
                    .map(from_micros),
            })
        })
        .collect()
}

/// The candidate's latest parse (§5.1): the `succeeded` parse of an eligible document with the
/// latest `received_on`, then the latest `created_at`. It is never used for a score.
pub fn latest_parse(parses: &[Parse], eligible: &HashSet<Uuid>) -> Option<Uuid> {
    parses
        .iter()
        .filter(|parse| parse.status == ParseStatus::Succeeded)
        .filter(|parse| eligible.contains(&parse.document_id))
        .max_by_key(|parse| (&parse.received_on, parse.created_at, parse.id))
        .map(|parse| parse.id)
}

/// The candidate response's `resume` member. A candidate with no document has none.
pub struct Summary {
    pub latest_parse_id: Option<Uuid>,
    /// Of the newest parse of an eligible document.
    pub status: Option<ParseStatus>,
    /// The newest parse that has read an eligible document warns.
    pub authenticity_warning: bool,
    pub pending_review_count: u32,
}

const SUMMARY_DOCUMENTS: &str = "SELECT d.id, d.candidate_id, d.review_status, d.channel,
    d.sender_key_digest, s.contact_key_kind, s.contact_key_digest,
    s.confirmed_at IS NOT NULL AS confirmed, c.email, c.phone
FROM candidate_documents d
JOIN candidates c
  ON c.organization_id = d.organization_id AND c.business_unit_id = d.business_unit_id
  AND c.id = d.candidate_id
LEFT JOIN application_submissions s
  ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
  AND s.document_id = d.id
WHERE /*tenant*/d.organization_id = $1 AND d.business_unit_id = $2
  AND d.candidate_id = ANY($3) AND d.kind = 'resume'";

/// Whether a parse has read its document, and whether it warns.
macro_rules! warning_columns {
    () => {
        "(source_text IS NOT NULL OR authenticity_warnings <> '[]') AS has_read,
         (authenticity_warnings <> '[]' AND (extractor <> 'vision_ocr'
            OR talvoro_consent_active(organization_id, business_unit_id, candidate_id,
                'ai_scoring', consent_grant_id, to_timestamp($4::float8 / 1000000)))) AS flagged"
    };
}

const SUMMARY_PARSES: &str = concat!(
    "SELECT id, candidate_id, document_id, status,
         to_char(received_on, 'YYYY-MM-DD') AS received_on, ",
    warning_columns!(),
    " FROM resume_parses
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = ANY($3)
     ORDER BY created_at DESC, id DESC"
);

const FLAGS: &str = concat!(
    "SELECT document_id, ",
    warning_columns!(),
    " FROM resume_parses
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND document_id = ANY($3)
     ORDER BY created_at DESC, id DESC"
);

/// The resume summary of each of `candidates` that has a document.
pub async fn summaries(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    candidates: &[CandidateId],
    now: Timestamp,
) -> Result<HashMap<CandidateId, Summary>, DbError> {
    let organization = tx.organization_id();
    let ids: Vec<Uuid> = candidates.iter().map(|id| id.as_uuid()).collect();
    let documents = sqlx::query(&tenant_sql(SUMMARY_DOCUMENTS))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(&ids)
        .fetch_all(tx.conn())
        .await?;
    let mut summaries: HashMap<CandidateId, Summary> = HashMap::new();
    let mut eligible = HashSet::new();
    for row in &documents {
        let summary = summaries
            .entry(CandidateId::from_uuid(row.try_get("candidate_id")?))
            .or_insert(Summary {
                latest_parse_id: None,
                status: None,
                authenticity_warning: false,
                pending_review_count: 0,
            });
        if row.try_get::<&str, _>("review_status")? == ReviewStatus::PendingReview.as_str() {
            summary.pending_review_count += 1;
            continue;
        }
        let unconfirmed = row.try_get::<&str, _>("channel")? == DocumentChannel::FastApply.as_str()
            && !row.try_get::<bool, _>("confirmed")?;
        if !unconfirmed
            && under_current_key(
                keys,
                organization,
                row.try_get("email")?,
                row.try_get("phone")?,
                row,
            )?
        {
            eligible.insert(row.try_get::<Uuid, _>("id")?);
        }
    }
    let parses = sqlx::query(&tenant_sql(SUMMARY_PARSES))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(&ids)
        .bind(micros(now) as f64)
        .fetch_all(tx.conn())
        .await?;
    // Newest first, so the first of each kind wins.
    let mut read = HashSet::new();
    let mut latest: HashMap<CandidateId, String> = HashMap::new();
    for row in &parses {
        if !eligible.contains(&row.try_get::<Uuid, _>("document_id")?) {
            continue;
        }
        let candidate = CandidateId::from_uuid(row.try_get("candidate_id")?);
        let Some(summary) = summaries.get_mut(&candidate) else {
            continue;
        };
        let status = named(row, "status", ParseStatus::parse)?;
        summary.status.get_or_insert(status);
        if row.try_get::<bool, _>("has_read")? && read.insert(candidate) {
            summary.authenticity_warning = row.try_get("flagged")?;
        }
        if status == ParseStatus::Succeeded {
            let received: String = row.try_get("received_on")?;
            if latest.get(&candidate).is_none_or(|held| *held < received) {
                latest.insert(candidate, received);
                summary.latest_parse_id = Some(row.try_get("id")?);
            }
        }
    }
    Ok(summaries)
}

/// The resume document of each application that has one (§5.1a): the selected one while it is
/// eligible, else the newest eligible one of the application.
const APPLICATION_DOCUMENTS: &str = "\
SELECT a.id AS application_id, d.id, d.channel, d.sender_key_digest, s.contact_key_kind,
    s.contact_key_digest, c.email, c.phone
FROM applications a
JOIN candidates c
  ON c.organization_id = a.organization_id AND c.business_unit_id = a.business_unit_id
  AND c.id = a.candidate_id
JOIN candidate_documents d
  ON d.organization_id = a.organization_id AND d.business_unit_id = a.business_unit_id
  AND d.candidate_id = a.candidate_id
  AND (d.application_id = a.id OR d.id = a.resume_document_id)
LEFT JOIN application_submissions s
  ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
  AND s.document_id = d.id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = ANY($3)
  AND d.kind = 'resume' AND d.review_status = 'accepted'
  AND (d.channel <> 'fast_apply' OR s.confirmed_at IS NOT NULL)
ORDER BY a.id, (d.id = a.resume_document_id) IS TRUE DESC, d.created_at DESC, d.id DESC";

/// The resume document of each of `applications` that has one.
pub async fn application_documents(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    applications: &[Uuid],
) -> Result<HashMap<Uuid, Uuid>, DbError> {
    let organization = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(APPLICATION_DOCUMENTS))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(applications)
        .fetch_all(tx.conn())
        .await?;
    let mut documents = HashMap::new();
    for row in &rows {
        let application: Uuid = row.try_get("application_id")?;
        if documents.contains_key(&application) {
            continue;
        }
        let email = row.try_get("email")?;
        let phone = row.try_get("phone")?;
        if under_current_key(keys, organization, email, phone, row)? {
            documents.insert(application, row.try_get("id")?);
        }
    }
    Ok(documents)
}

/// Which of `applications` have a resume document whose parse warns (`authenticity_warning`).
pub async fn warned_applications(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    applications: &[Uuid],
    now: Timestamp,
) -> Result<HashSet<Uuid>, DbError> {
    let documents = application_documents(tx, keys, unit, applications).await?;
    warned_documents(tx, unit, &documents, now).await
}

/// [`warned_applications`] for a caller that has read the applications' documents
/// ([`application_documents`]).
pub async fn warned_documents(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    documents: &HashMap<Uuid, Uuid>,
    now: Timestamp,
) -> Result<HashSet<Uuid>, DbError> {
    if documents.is_empty() {
        return Ok(HashSet::new());
    }
    let ids: Vec<Uuid> = documents.values().copied().collect();
    let rows = sqlx::query(&tenant_sql(FLAGS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(&ids)
        .bind(micros(now) as f64)
        .fetch_all(tx.conn())
        .await?;
    let mut read = HashSet::new();
    let mut flagged = HashSet::new();
    for row in &rows {
        let document: Uuid = row.try_get("document_id")?;
        if row.try_get::<bool, _>("has_read")?
            && read.insert(document)
            && row.try_get::<bool, _>("flagged")?
        {
            flagged.insert(document);
        }
    }
    Ok(documents
        .iter()
        .filter(|(_, document)| flagged.contains(document))
        .map(|(application, _)| *application)
        .collect())
}

/// Sets the application's resume document. The caller holds the candidate's row and has checked
/// that the document is eligible.
pub async fn select_document(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
    document: Uuid,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(
        "UPDATE applications SET resume_document_id = $4
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(application)
    .bind(document)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The candidate of an application of `unit`.
pub async fn application_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<Option<CandidateId>, DbError> {
    let candidate: Option<Uuid> = sqlx::query_scalar(&tenant_sql(
        "SELECT candidate_id FROM applications
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(application)
    .fetch_optional(tx.conn())
    .await?;
    Ok(candidate.map(CandidateId::from_uuid))
}
