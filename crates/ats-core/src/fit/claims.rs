//! The claims on the paid calls of a score or an explanation (resume matching spec §§7.6, 7.7):
//! one row per application, purpose and input hash, at most five calls, counted before the call.
//!
//! Lock order (ADR 0008 §3): a transaction that touches a claim locks it after the job row and
//! before the evaluation row and any write that refreshes the ranking state.

use std::collections::HashSet;

use jiff::Timestamp;
use uuid::Uuid;

use crate::ai::LlmError;
use crate::db::DbError;
use crate::ids::BusinessUnitId;
use crate::repo::tenant_sql;
use crate::tenancy::TenantTx;

/// A call that failed after it was sent, or could not be accounted for, and may be asked for
/// again. Reads do not count it as a failure.
pub(crate) const ASK_AGAIN_CODE: &str = "provider_unavailable";

const TAKE: &str = "\
INSERT INTO ai_fit_call_claims AS c (id, organization_id, business_unit_id, candidate_id,
    application_id, purpose, input_hash, calls, claimed_at)
VALUES ($1, $2, $3, $4, $5, $6, $7, 1, to_timestamp($8::float8 / 1000000))
ON CONFLICT (organization_id, application_id, purpose, input_hash) DO UPDATE
    SET calls = c.calls + 1, claimed_at = EXCLUDED.claimed_at
    WHERE veytor_fit_claim_open(c.calls, c.claimed_at, EXCLUDED.claimed_at)
RETURNING id";

/// What one claim is for.
pub(crate) struct Claimed<'a> {
    pub unit: BusinessUnitId,
    pub candidate: Uuid,
    pub application: Uuid,
    pub purpose: &'a str,
    pub input_hash: [u8; 32],
}

/// Counts one call, or `None` when no call may be made now. The caller commits before it calls.
pub(crate) async fn take(
    tx: &mut TenantTx,
    wanted: &Claimed<'_>,
    now: Timestamp,
) -> Result<Option<Uuid>, DbError> {
    Ok(sqlx::query_scalar(TAKE)
        .bind(Uuid::new_v4())
        .bind(tx.organization_id().as_uuid())
        .bind(wanted.unit.as_uuid())
        .bind(wanted.candidate)
        .bind(wanted.application)
        .bind(wanted.purpose)
        .bind(&wanted.input_hash[..])
        .bind(now.as_microsecond() as f64)
        .fetch_optional(tx.conn())
        .await?)
}

/// Takes back the count of a call that sent nothing.
pub(crate) async fn give_back(tx: &mut TenantTx, claim: Uuid) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(
        "UPDATE ai_fit_call_claims SET calls = calls - 1, claimed_at = NULL
         WHERE /*tenant*/organization_id = $1 AND id = $2 AND calls > 0",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(claim)
    .execute(tx.conn())
    .await?;
    Ok(())
}

pub(crate) async fn lock(
    tx: &mut TenantTx,
    application: Uuid,
    purpose: &str,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(
        "SELECT 1 FROM ai_fit_call_claims
         WHERE /*tenant*/organization_id = $1 AND application_id = $2 AND purpose = $3
         ORDER BY input_hash
         FOR UPDATE",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(application)
    .bind(purpose)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Lets the next claim pass at once, keeping the count: for a run that asks for itself again.
/// With `input_hash`, only the claim of those inputs: another one may be of a call in flight.
pub(crate) async fn no_wait(
    tx: &mut TenantTx,
    application: Uuid,
    purpose: &str,
    input_hash: Option<[u8; 32]>,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(
        "UPDATE ai_fit_call_claims SET claimed_at = NULL
         WHERE /*tenant*/organization_id = $1 AND application_id = $2 AND purpose = $3
           AND ($4::bytea IS NULL OR input_hash = $4)",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(application)
    .bind(purpose)
    .bind(input_hash.map(|hash| hash.to_vec()))
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Deletes the claims of a purpose once its result is stored, or of both for a request by staff.
pub(crate) async fn clear(
    tx: &mut TenantTx,
    application: Uuid,
    purpose: Option<&str>,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(
        "DELETE FROM ai_fit_call_claims
         WHERE /*tenant*/organization_id = $1 AND application_id = $2
           AND ($3::text IS NULL OR purpose = $3)",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(application)
    .bind(purpose)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The applications of `applications` whose scoring call for those inputs may not be claimed
/// now, each with the inputs digest.
pub(crate) async fn closed_scores(
    tx: &mut TenantTx,
    applications: &[Uuid],
    now: Timestamp,
) -> Result<HashSet<(Uuid, String)>, DbError> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(&tenant_sql(
        "SELECT application_id, encode(input_hash, 'hex') FROM ai_fit_call_claims
         WHERE /*tenant*/organization_id = $1 AND application_id = ANY($2)
           AND purpose = 'fit.embed'
           AND NOT veytor_fit_claim_open(calls, claimed_at, to_timestamp($3::float8 / 1000000))",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(applications)
    .bind(now.as_microsecond() as f64)
    .fetch_all(tx.conn())
    .await?;
    Ok(rows.into_iter().collect())
}

/// Whether a call that reached the provider, and ended with `cause`, may be asked for again. A
/// budget, rate or storage refusal here is our own: a retry or the repair attempt was refused
/// after the first request was sent.
pub(crate) fn may_ask_again(cause: &LlmError) -> bool {
    match cause {
        LlmError::ProviderRateLimited { .. }
        | LlmError::ProviderUnavailable
        | LlmError::Timeout
        | LlmError::BudgetExhausted { .. }
        | LlmError::RateLimited { .. }
        | LlmError::Storage(_) => true,
        LlmError::SchemaViolation
        | LlmError::AuthenticationFailed
        | LlmError::ProviderRejected { .. }
        | LlmError::InputTooLarge { .. }
        | LlmError::Unsupported { .. }
        | LlmError::NotConfigured => false,
    }
}
