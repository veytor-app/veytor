//! `fit_explanations` (resume-parsing-matching-and-explainability spec §§5.7, 7.9). Every
//! function works in the caller's transaction.

use jiff::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use super::explanation::{ExplanationItem, ExplanationStatus};
use crate::db::DbError;
use crate::repo::{self, tenant_sql};
use crate::tenancy::TenantTx;

/// The explanation of an application with this input hash. A succeeded one is read only under
/// the candidate's active grant.
const CURRENT: &str = "\
SELECT status, items::text AS items, downgraded_count, resume_parse_id, ai_audit_entry_id,
    (extract(epoch FROM completed_at) * 1000000)::bigint AS completed_at
FROM fit_explanations
WHERE /*tenant*/organization_id = $1 AND application_id = $2 AND input_hash = $3
  AND (status <> 'succeeded'
       OR talvoro_consent_active(organization_id, business_unit_id, candidate_id, 'ai_scoring',
              consent_grant_id, to_timestamp($4::float8 / 1000000)))";

const DELETE_STALE: &str = "\
DELETE FROM fit_explanations
WHERE /*tenant*/organization_id = $1 AND application_id = $2 AND input_hash <> $3";

/// The unit, candidate and job are the application's own.
const UPSERT: &str = "\
INSERT INTO fit_explanations (id, organization_id, business_unit_id, candidate_id, job_id,
    application_id, input_hash, resume_parse_id, status, items, downgraded_count,
    consent_grant_id, failure_code, ai_audit_entry_id, created_at, completed_at)
SELECT $4, a.organization_id, a.business_unit_id, a.candidate_id, a.job_id, a.id, $3, $5, $6,
    $7::jsonb, $8, $9, $10, $11, to_timestamp($12::float8 / 1000000),
    CASE WHEN $6 <> 'pending' THEN to_timestamp($12::float8 / 1000000) END
FROM applications a
WHERE /*tenant*/a.organization_id = $1 AND a.id = $2
ON CONFLICT (organization_id, candidate_id, job_id, input_hash) DO UPDATE SET
    application_id = EXCLUDED.application_id, resume_parse_id = EXCLUDED.resume_parse_id,
    status = EXCLUDED.status, items = EXCLUDED.items,
    downgraded_count = EXCLUDED.downgraded_count, consent_grant_id = EXCLUDED.consent_grant_id,
    failure_code = EXCLUDED.failure_code, ai_audit_entry_id = EXCLUDED.ai_audit_entry_id,
    completed_at = EXCLUDED.completed_at";

/// What an explanation run has to store.
pub enum ExplanationOutcome<'a> {
    Pending,
    Succeeded {
        items: &'a [ExplanationItem],
        downgraded_count: u32,
        consent_grant_id: Uuid,
        ai_audit_entry_id: Uuid,
    },
    Failed {
        failure_code: &'a str,
    },
}

pub struct NewExplanation<'a> {
    pub application_id: Uuid,
    pub input_hash: [u8; 32],
    pub resume_parse_id: Uuid,
    pub outcome: ExplanationOutcome<'a>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredExplanation {
    pub status: ExplanationStatus,
    pub items: Vec<ExplanationItem>,
    pub downgraded_count: u32,
    pub resume_parse_id: Uuid,
    pub ai_audit_entry_id: Option<Uuid>,
    pub completed_at: Option<Timestamp>,
}

/// The current explanation of an application: the one of `input_hash`, and for a succeeded one,
/// of the grant active at `now`.
pub async fn current_explanation(
    tx: &mut TenantTx,
    application_id: Uuid,
    input_hash: &[u8; 32],
    now: Timestamp,
) -> Result<Option<StoredExplanation>, DbError> {
    let row = sqlx::query(&tenant_sql(CURRENT))
        .bind(tx.organization_id().as_uuid())
        .bind(application_id)
        .bind(&input_hash[..])
        .bind(now.as_microsecond() as f64)
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let unreadable = || DbError::Query("a stored explanation does not parse".into());
    Ok(Some(StoredExplanation {
        status: ExplanationStatus::parse(row.try_get("status")?).ok_or_else(unreadable)?,
        items: serde_json::from_str(row.try_get("items")?).map_err(|_| unreadable())?,
        downgraded_count: u32::try_from(row.try_get::<i32, _>("downgraded_count")?)
            .map_err(|_| unreadable())?,
        resume_parse_id: row.try_get("resume_parse_id")?,
        ai_audit_entry_id: row.try_get("ai_audit_entry_id")?,
        completed_at: row
            .try_get::<Option<i64>, _>("completed_at")?
            .map(repo::from_micros),
    }))
}

/// Stores the explanation of `input_hash` and deletes the application's others. `false`: the
/// organization has no such application, and nothing was stored.
///
/// The caller has checked, in this transaction and under its locks, that `input_hash` is still
/// the application's and that the grant is active.
pub async fn store_explanation(
    tx: &mut TenantTx,
    new: &NewExplanation<'_>,
    now: Timestamp,
) -> Result<bool, DbError> {
    let organization = tx.organization_id().as_uuid();
    let (status, items, downgraded, grant, failure, entry) = match new.outcome {
        ExplanationOutcome::Pending => (ExplanationStatus::Pending, &[][..], 0, None, None, None),
        ExplanationOutcome::Succeeded {
            items,
            downgraded_count,
            consent_grant_id,
            ai_audit_entry_id,
        } => (
            ExplanationStatus::Succeeded,
            items,
            downgraded_count,
            Some(consent_grant_id),
            None,
            Some(ai_audit_entry_id),
        ),
        ExplanationOutcome::Failed { failure_code } => (
            ExplanationStatus::Failed,
            &[][..],
            0,
            None,
            Some(failure_code),
            None,
        ),
    };
    let items = serde_json::to_string(items)
        .map_err(|_| DbError::Query("an explanation does not serialize".into()))?;
    sqlx::query(&tenant_sql(DELETE_STALE))
        .bind(organization)
        .bind(new.application_id)
        .bind(&new.input_hash[..])
        .execute(tx.conn())
        .await?;
    let stored = sqlx::query(&tenant_sql(UPSERT))
        .bind(organization)
        .bind(new.application_id)
        .bind(&new.input_hash[..])
        .bind(Uuid::new_v4())
        .bind(new.resume_parse_id)
        .bind(status.as_str())
        .bind(items)
        .bind(i32::try_from(downgraded).unwrap_or(i32::MAX))
        .bind(grant)
        .bind(failure)
        .bind(entry)
        .bind(now.as_microsecond() as f64)
        .execute(tx.conn())
        .await?;
    Ok(stored.rows_affected() == 1)
}
