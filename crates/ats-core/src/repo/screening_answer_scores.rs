//! Final results for a screening question (async screening §5.5).

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::types::Json;
use uuid::Uuid;

use super::{micros, tenant_sql};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId};
use crate::tenancy::TenantTx;

/// Only identifiers and character offsets belong in a stored evaluation.
#[derive(Serialize, Deserialize)]
pub struct Evidence {
    pub message_id: Uuid,
    pub start: u32,
    pub end: u32,
}

#[derive(Serialize, Deserialize)]
pub struct CriterionResult {
    pub criterion_id: Uuid,
    pub met: bool,
    pub unverified: bool,
    pub evidence: Vec<Evidence>,
}

/// Older rows may contain extra fields. Project only the typed fields on read, but
/// reject any input that would lose a member at either level before writing it.
fn checked_results(input: &Value) -> Result<Vec<CriterionResult>, DbError> {
    let invalid = || DbError::Query("invalid screening criteria results".into());
    let results: Vec<CriterionResult> =
        serde_json::from_value(input.clone()).map_err(|_| invalid())?;
    if serde_json::to_value(&results).map_err(|_| invalid())? != *input {
        return Err(invalid());
    }
    Ok(results)
}

/// The caller supplies the result of the winning turn, including its audit reference.
#[derive(Clone)]
pub struct AnswerScore {
    pub status: String,
    pub reason: Option<String>,
    pub score: Option<i16>,
    pub criteria_results: Option<Value>,
    pub vague: Option<bool>,
    pub ai_audit_log_id: Option<Uuid>,
    pub scored_at: Timestamp,
}

/// Insert once, in the transaction of the turn decision. Recheck the candidate under
/// the erasure lock so a late writer cannot restore a deleted result.
pub async fn store(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    session: Uuid,
    question: Uuid,
    result: &AnswerScore,
) -> Result<bool, DbError> {
    let criteria = result
        .criteria_results
        .as_ref()
        .map(checked_results)
        .transpose()?;
    if super::candidates::get_for_update(tx, unit, candidate)
        .await?
        .is_none_or(|row| row.is_anonymized())
    {
        return Ok(false);
    }
    const INSERT: &str = "INSERT INTO screening_answer_scores
        (id, organization_id, business_unit_id, candidate_id, session_id, question_id,
         status, reason, score, criteria_results, vague, ai_audit_log_id, scored_at)
        SELECT $2, organization_id, business_unit_id, candidate_id, id, $6,
            $7, $8, $9, $10, $11, $12, to_timestamp($13::float8 / 1000000)
        FROM messaging_sessions
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $3
          AND candidate_id = $4 AND id = $5 AND recipient_unverified_at IS NULL
          AND questions_snapshot @> jsonb_build_array(jsonb_build_object('id', $6::uuid))
        ON CONFLICT (organization_id, session_id, question_id) DO NOTHING";
    Ok(sqlx::query(&tenant_sql(INSERT))
        .bind(tx.organization_id().as_uuid())
        .bind(Uuid::new_v4())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(session)
        .bind(question)
        .bind(&result.status)
        .bind(&result.reason)
        .bind(result.score)
        .bind(criteria.map(Json))
        .bind(result.vague)
        .bind(result.ai_audit_log_id)
        .bind(micros(result.scored_at))
        .execute(tx.conn())
        .await?
        .rows_affected()
        == 1)
}

/// Staff projection. Keep the audit reference and timestamp out of this read.
#[derive(sqlx::FromRow)]
pub struct QuestionScore {
    pub question_id: Uuid,
    pub status: String,
    pub reason: Option<String>,
    pub score: Option<i16>,
    pub criteria_results: Option<Json<Vec<CriterionResult>>>,
    pub vague: Option<bool>,
}

pub async fn for_session(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
) -> Result<Vec<QuestionScore>, DbError> {
    const SCORES: &str =
        "SELECT a.question_id, a.status, a.reason, a.score, a.criteria_results, a.vague
        FROM screening_answer_scores a
        JOIN messaging_sessions s ON s.organization_id = a.organization_id
            AND s.business_unit_id = a.business_unit_id AND s.id = a.session_id
        JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
            (a.organization_id, a.business_unit_id, a.candidate_id)
        WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.session_id = $3
          AND s.recipient_unverified_at IS NULL AND c.anonymized_at IS NULL";
    Ok(sqlx::query_as(&tenant_sql(SCORES))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .fetch_all(tx.conn())
        .await?)
}

/// Retain the scored outcome for funnel counts and clear the evidence on erasure.
pub(crate) async fn erase(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    const ERASE: &str = "UPDATE screening_answer_scores SET criteria_results = NULL
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    sqlx::query(&tenant_sql(ERASE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}
