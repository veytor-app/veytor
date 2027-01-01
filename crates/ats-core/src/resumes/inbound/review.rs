//! A staff member's decision on a `pending_review` document, from inbound email or an API key
//! upload (resume matching spec §7.1).

use jiff::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{ApplicationId, BusinessUnitId, CandidateId, JobId};
use crate::pipeline::applications::{self, ApplicationError, Dispatch};
use crate::pipeline::automations::StageEntryDispatch;
use crate::pipeline::events;
use crate::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::repo::candidates::CreatedBy;
use crate::repo::object_deletions::{self, DeletionReason, Due, NewDeletion};
use crate::repo::{self, tenant_sql};
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

use super::super::ReviewStatus;
use super::super::hooks::Hooks;

/// The document, with the job its message asked for.
const DOCUMENT: &str = "SELECT d.review_status, d.object_key, d.application_id, r.job_id
FROM candidate_documents d
LEFT JOIN LATERAL (
    SELECT job_id FROM inbound_email_receipts r
    WHERE d.channel = 'inbound_email' AND r.organization_id = d.organization_id
      AND r.business_unit_id = d.business_unit_id AND r.candidate_id = d.candidate_id
      AND d.id = ANY(r.document_ids)
    ORDER BY r.created_at, r.id LIMIT 1
) r ON true
WHERE /*tenant*/d.organization_id = $1 AND d.business_unit_id = $2 AND d.candidate_id = $3
  AND d.id = $4";

const APPLICATION: &str = "SELECT id FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND job_id = $4";

const ACCEPT: &str = "UPDATE candidate_documents
SET review_status = 'accepted', application_id = COALESCE($3, application_id)
WHERE /*tenant*/organization_id = $1 AND id = $2";

const DELETE: &str = "DELETE FROM candidate_documents
WHERE /*tenant*/organization_id = $1 AND id = $2";

const SHARED: &str = "SELECT EXISTS (SELECT 1 FROM candidate_documents
    WHERE /*tenant*/organization_id = $1 AND object_key = $2)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Accept,
    Reject,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Reject => "reject",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReviewError {
    #[error("no such document")]
    NotFound,
    #[error("the document does not wait for a review")]
    NotPending,
    /// The accept would create an application and the reviewer may not.
    #[error("the reviewer may not create applications")]
    Forbidden,
    /// The intake refused the application: nothing changed.
    #[error(transparent)]
    Application(#[from] ApplicationError),
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<sqlx::Error> for ReviewError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error.into())
    }
}

/// Who decides, and what they may do.
pub struct Reviewer {
    pub by: CreatedBy,
    /// Holds `applications.manage` in the unit.
    pub creates_applications: bool,
    pub trace_id: Option<TraceId>,
}

/// Accepts or rejects a document. The caller holds the candidate's row in a guarded
/// transaction and has refused an anonymized candidate. An accept of a mailed-in document whose
/// message named a job creates the application, or links the one the candidate has.
#[allow(clippy::too_many_arguments)]
pub async fn review(
    tx: &mut TenantTx,
    hooks: Hooks<'_>,
    stages: &dyn StageEntryDispatch,
    unit: BusinessUnitId,
    candidate: CandidateId,
    document: Uuid,
    decision: Decision,
    reviewer: &Reviewer,
    now: Timestamp,
) -> Result<(), ReviewError> {
    let organization = tx.organization_id().as_uuid();
    let row = sqlx::query(&tenant_sql(DOCUMENT))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(document)
        .fetch_optional(tx.conn())
        .await?
        .ok_or(ReviewError::NotFound)?;
    if row.try_get::<&str, _>("review_status")? != ReviewStatus::PendingReview.as_str() {
        return Err(ReviewError::NotPending);
    }
    let mut application: Option<Uuid> = None;
    match decision {
        Decision::Accept => {
            if let Some(job) = row.try_get::<Option<Uuid>, _>("job_id")? {
                application =
                    Some(application_for(tx, stages, unit, candidate, job, reviewer, now).await?);
            }
            sqlx::query(&tenant_sql(ACCEPT))
                .bind(organization)
                .bind(document)
                .bind(application)
                .execute(tx.conn())
                .await?;
            hooks
                .document_eligible(tx, unit, candidate, document, now)
                .await?;
        }
        Decision::Reject => {
            sqlx::query(&tenant_sql(DELETE))
                .bind(organization)
                .bind(document)
                .execute(tx.conn())
                .await?;
            queue_unshared(tx, &row.try_get::<String, _>("object_key")?, now).await?;
        }
    }
    // The card's warning and the candidate's pending count may change.
    events::record_candidates_changed(tx, unit, candidate).await?;
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: reviewer.by.actor(),
            subject: Subject::Candidate(candidate),
            event: AuditEvent::CandidateDocumentReviewed {
                document_id: document,
                decision: decision.as_str(),
                application_id: application,
            },
            trace_id: reviewer.trace_id.clone(),
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}

async fn application_for(
    tx: &mut TenantTx,
    stages: &dyn StageEntryDispatch,
    unit: BusinessUnitId,
    candidate: CandidateId,
    job: Uuid,
    reviewer: &Reviewer,
    now: Timestamp,
) -> Result<Uuid, ReviewError> {
    let held: Option<Uuid> = sqlx::query_scalar(&tenant_sql(APPLICATION))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(job)
        .fetch_optional(tx.conn())
        .await?;
    if let Some(application) = held {
        return Ok(application);
    }
    if !reviewer.creates_applications {
        return Err(ReviewError::Forbidden);
    }
    let created: ApplicationId = applications::create(
        tx,
        unit,
        applications::Intake {
            job: JobId::from_uuid(job),
            candidate,
            created_by: reviewer.by,
            dispatch: Dispatch::Enqueue,
            source: "email",
            referral_link: None,
            trace_id: reviewer.trace_id.clone(),
            at: now,
        },
        stages,
    )
    .await?;
    crate::spam::detect::enqueue(tx, unit, created).await?;
    Ok(created.as_uuid())
}

/// Queues the deletion of a rejected document's object, unless another document shares it.
async fn queue_unshared(
    tx: &mut TenantTx,
    object_key: &str,
    now: Timestamp,
) -> Result<(), DbError> {
    let shared: bool = sqlx::query_scalar(&tenant_sql(SHARED))
        .bind(tx.organization_id().as_uuid())
        .bind(object_key)
        .fetch_one(tx.conn())
        .await?;
    if shared {
        return Ok(());
    }
    let object_key = ObjectKey::parse(object_key)
        .map_err(|_| DbError::Query("a document has an invalid object key".into()))?;
    let deletion = NewDeletion {
        object_key: &object_key,
        reason: DeletionReason::Disposed,
        erasure_request_id: None,
        due: Due::AtOnce,
    };
    object_deletions::schedule(tx, &deletion, now)
        .await
        .map_err(|error| DbError::Query(error.to_string().into()))?;
    Ok(())
}
