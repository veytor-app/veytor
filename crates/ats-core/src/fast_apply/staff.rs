//! What staff read about Fast Apply (career-site-and-fast-apply §§5.12, 7.6, 7.9): the
//! confirmation email ceiling, a job's dropped submissions, a candidate's documents, and the
//! intake of an application. Every row they reach comes from a confirmed submission, or names
//! nobody.

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::{DocumentContentKind, DocumentKind, IntakeDropReason};
use crate::referrals::{self, Referrer};
use crate::db::DbError;
use crate::ids::{ApplicationId, BusinessUnitId, CandidateDocumentId, CandidateId, JobId};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

const CEILING: &str = "SELECT confirmation_email_daily_ceiling FROM organizations WHERE id = $1";

const SET_CEILING: &str =
    "UPDATE organizations SET confirmation_email_daily_ceiling = $2 WHERE id = $1";

const DAY: &str = "SELECT sent::bigint AS sent,
    (extract(epoch FROM reached_at) * 1000000)::bigint AS reached_at
FROM confirmation_email_days
WHERE /*tenant*/organization_id = $1
  AND day = (to_timestamp($2::float8 / 1000000) AT TIME ZONE 'UTC')::date";

const JOB: &str = "SELECT id FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const DROPS: &str = "SELECT reason, dropped_count,
    (extract(epoch FROM last_dropped_at) * 1000000)::bigint AS last_dropped_at
FROM job_intake_drops
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
ORDER BY reason";

const DOCUMENTS: &str = "SELECT d.id, d.kind, d.content_kind, d.size_bytes, d.file_name,
    d.application_id, s.id AS submission_id,
    (extract(epoch FROM d.created_at) * 1000000)::bigint AS created_at
FROM candidate_documents d
JOIN application_submissions s ON s.organization_id = d.organization_id AND s.document_id = d.id
WHERE /*tenant*/d.organization_id = $1 AND d.business_unit_id = $2 AND d.candidate_id = $3
ORDER BY d.created_at DESC, d.id DESC";

const OBJECT_KEY: &str = "SELECT object_key FROM candidate_documents
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3 AND id = $4";

const APPLICATION: &str = "SELECT source, source_detail, knockout_flagged, candidate_id
FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const SUBMISSIONS: &str = "SELECT id, kind, contact_key_kind, confirmed_via, document_id,
    knockout_answers::text AS knockout_answers, knockout_flagged,
    privacy_notice::text AS privacy_notice, submitted_contact::text AS submitted_contact,
    tax_id_kind, tax_id_digest, identity_mismatch, form_revision,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM confirmed_at) * 1000000)::bigint AS confirmed_at
FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
  AND confirmed_at IS NOT NULL
ORDER BY created_at, id";

/// The confirmation emails of one UTC day.
pub struct EmailUsage {
    pub daily_ceiling: i32,
    pub sent: i64,
    /// When the day's first email was refused at the ceiling.
    pub reached_at: Option<Timestamp>,
}

pub async fn email_ceiling(tx: &mut TenantTx) -> Result<i32, DbError> {
    Ok(sqlx::query_scalar(CEILING)
        .bind(tx.organization_id().as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

pub async fn set_email_ceiling(tx: &mut TenantTx, ceiling: i32) -> Result<(), DbError> {
    sqlx::query(SET_CEILING)
        .bind(tx.organization_id().as_uuid())
        .bind(ceiling)
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub async fn email_usage(tx: &mut TenantTx, now: Timestamp) -> Result<EmailUsage, DbError> {
    let daily_ceiling = email_ceiling(tx).await?;
    let day = sqlx::query(&tenant_sql(DAY))
        .bind(tx.organization_id().as_uuid())
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?;
    let (sent, reached_at) = match day {
        Some(row) => (
            row.try_get("sent")?,
            row.try_get::<Option<i64>, _>("reached_at")?
                .map(from_micros),
        ),
        None => (0, None),
    };
    Ok(EmailUsage {
        daily_ceiling,
        sent,
        reached_at,
    })
}

/// How many submissions to a job were dropped for one reason, with nothing about whose.
pub struct IntakeDrop {
    pub reason: IntakeDropReason,
    pub dropped_count: i64,
    pub last_dropped_at: Timestamp,
}

/// The drops of `job`, or `None` when the unit has no such job.
pub async fn intake_drops(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Option<Vec<IntakeDrop>>, DbError> {
    let organization = tx.organization_id().as_uuid();
    let found = sqlx::query(&tenant_sql(JOB))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    if found.is_none() {
        return Ok(None);
    }
    let rows = sqlx::query(&tenant_sql(DROPS))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok(IntakeDrop {
                reason: named(row, "reason", IntakeDropReason::parse)?,
                dropped_count: row.try_get("dropped_count")?,
                last_dropped_at: from_micros(row.try_get("last_dropped_at")?),
            })
        })
        .collect::<Result<_, DbError>>()
        .map(Some)
}

/// One document of a candidate. The file name is candidate PII.
pub struct Document {
    pub id: CandidateDocumentId,
    pub kind: DocumentKind,
    pub content_kind: DocumentContentKind,
    pub size_bytes: i64,
    pub file_name: Option<String>,
    pub application_id: Option<Uuid>,
    pub submission_id: Uuid,
    pub created_at: Timestamp,
}

/// The candidate's documents, newest first.
pub async fn documents(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Vec<Document>, DbError> {
    let rows = sqlx::query(&tenant_sql(DOCUMENTS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok(Document {
                id: CandidateDocumentId::from_uuid(row.try_get("id")?),
                kind: named(row, "kind", DocumentKind::parse)?,
                content_kind: named(row, "content_kind", DocumentContentKind::parse)?,
                size_bytes: row.try_get("size_bytes")?,
                file_name: row.try_get("file_name")?,
                application_id: row.try_get("application_id")?,
                submission_id: row.try_get("submission_id")?,
                created_at: from_micros(row.try_get("created_at")?),
            })
        })
        .collect()
}

/// The stored object of one document of the candidate.
pub async fn document_object(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    document: CandidateDocumentId,
) -> Result<Option<ObjectKey>, DbError> {
    let key: Option<String> = sqlx::query_scalar(&tenant_sql(OBJECT_KEY))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(document.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    key.map(|key| {
        ObjectKey::parse(&key)
            .map_err(|_| DbError::Query("a document has an invalid object key".into()))
    })
    .transpose()
}

/// One confirmed submission of an application. `submitted_contact` is candidate PII, and the
/// JSON members are as stored.
pub struct Submission {
    pub id: Uuid,
    pub kind: String,
    pub contact_key_kind: String,
    pub confirmed_via: String,
    pub document_id: Uuid,
    pub knockout_answers: String,
    pub knockout_flagged: bool,
    pub privacy_notice: String,
    pub submitted_contact: String,
    pub tax_id: Option<(String, Vec<u8>)>,
    pub identity_mismatch: Vec<String>,
    pub form_revision: String,
    pub created_at: Timestamp,
    pub confirmed_at: Timestamp,
}

pub struct ApplicationIntake {
    pub candidate_id: CandidateId,
    pub source: String,
    pub source_detail: Option<String>,
    /// Who referred the application, when its source is `referral`.
    pub referrer: Option<Referrer>,
    pub knockout_flagged: bool,
    /// Oldest first.
    pub submissions: Vec<Submission>,
}

/// The intake of an application, or `None` for one without submissions.
pub async fn application_intake(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
) -> Result<Option<ApplicationIntake>, DbError> {
    let organization = tx.organization_id().as_uuid();
    let rows = sqlx::query(&tenant_sql(SUBMISSIONS))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let submissions = rows.iter().map(submission).collect::<Result<Vec<_>, _>>()?;
    let row = sqlx::query(&tenant_sql(APPLICATION))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    Ok(Some(ApplicationIntake {
        candidate_id: CandidateId::from_uuid(row.try_get("candidate_id")?),
        source: row.try_get("source")?,
        source_detail: row.try_get("source_detail")?,
        referrer: referrals::referrer(tx, unit, application).await?,
        knockout_flagged: row.try_get("knockout_flagged")?,
        submissions,
    }))
}

fn submission(row: &PgRow) -> Result<Submission, DbError> {
    let tax_id_kind: Option<String> = row.try_get("tax_id_kind")?;
    let tax_id_digest: Option<Vec<u8>> = row.try_get("tax_id_digest")?;
    Ok(Submission {
        id: row.try_get("id")?,
        kind: row.try_get("kind")?,
        contact_key_kind: row.try_get("contact_key_kind")?,
        confirmed_via: row.try_get("confirmed_via")?,
        document_id: row.try_get("document_id")?,
        knockout_answers: row.try_get("knockout_answers")?,
        knockout_flagged: row.try_get("knockout_flagged")?,
        privacy_notice: row.try_get("privacy_notice")?,
        submitted_contact: row.try_get("submitted_contact")?,
        tax_id: tax_id_kind.zip(tax_id_digest),
        identity_mismatch: row.try_get("identity_mismatch")?,
        form_revision: row.try_get("form_revision")?,
        created_at: from_micros(row.try_get("created_at")?),
        confirmed_at: from_micros(row.try_get("confirmed_at")?),
    })
}

fn named<T>(row: &PgRow, column: &str, parse: fn(&str) -> Option<T>) -> Result<T, DbError> {
    let value: String = row.try_get(column)?;
    parse(&value).ok_or_else(|| DbError::Query("an unknown stored name".into()))
}
