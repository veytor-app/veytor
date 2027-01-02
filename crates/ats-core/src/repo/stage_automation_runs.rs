//! Tenant-scoped storage for stage-entry automation runs.

use std::time::Duration;

use crate::pipeline::stages::Automation;
use std::collections::HashMap;

use jiff::Timestamp;
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, JobId, StageAutomationRunId, StageTransitionId};
use crate::repo::{micros, tenant_sql};
use crate::tenancy::{SystemTx, TenantTx};

/// Ends the candidate emails of `transitions` that must never reach the mailbox: the offer was
/// signed through a shared link (offers spec §7.8).
pub(crate) async fn skip_shared(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    transitions: &[StageTransitionId],
    at: Timestamp,
) -> Result<(), DbError> {
    const SKIP: &str = "
UPDATE stage_automation_runs
SET status = 'skipped', outcome_code = 'shared_record', completed_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND transition_id = ANY($3)
  AND automation_json ->> 'type' = 'send_candidate_email' AND status = 'pending'";
    sqlx::query(&tenant_sql(SKIP))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(
            transitions
                .iter()
                .map(|id| id.as_uuid())
                .collect::<Vec<_>>(),
        )
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Ends the candidate emails of an application whose candidate has no address, so that no
/// delivery claims them and an address added later does not revive them.
pub(crate) async fn skip_no_email(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
    at: Timestamp,
) -> Result<(), DbError> {
    const SKIP: &str = "
UPDATE stage_automation_runs
SET status = 'skipped', outcome_code = 'no_email', completed_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
  AND automation_json ->> 'type' = 'send_candidate_email' AND status = 'pending'";
    sqlx::query(&tenant_sql(SKIP))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Snapshot each automation of each transition while the stage is locked. Each recipient gets its
/// own run.
pub(crate) async fn insert(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    transitions: &[StageTransitionId],
    at: Timestamp,
) -> Result<(), DbError> {
    const INSERT: &str = "
INSERT INTO stage_automation_runs
    (organization_id, business_unit_id, application_id, transition_id,
     automation_id, recipient_user_id, automation_json, created_at)
SELECT t.organization_id, t.business_unit_id, t.application_id, t.id,
       (automation ->> 'id')::uuid, recipient::uuid, automation, to_timestamp($4::float8 / 1000000)
FROM stage_transitions t
JOIN pipeline_stages s ON (s.organization_id, s.business_unit_id, s.job_id, s.id) =
                         (t.organization_id, t.business_unit_id, t.job_id, t.to_stage_id)
CROSS JOIN LATERAL jsonb_array_elements(s.entry_automations_json) AS automation
CROSS JOIN LATERAL jsonb_array_elements_text(
    CASE WHEN automation ->> 'type' = 'notify_users' THEN automation -> 'user_ids'
         ELSE '[null]'::jsonb END
) AS recipient
WHERE /*tenant*/t.organization_id = $1 AND t.business_unit_id = $2 AND t.id = ANY($3)";
    sqlx::query(&tenant_sql(INSERT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(
            transitions
                .iter()
                .map(|id| id.as_uuid())
                .collect::<Vec<_>>(),
        )
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) struct Work {
    pub id: StageAutomationRunId,
    pub business_unit_id: BusinessUnitId,
    pub application_id: Uuid,
    pub candidate_id: CandidateId,
    pub job_id: JobId,
    pub to_stage_id: Uuid,
    pub automation_id: Uuid,
    pub has_recipient: bool,
    pub assessment: bool,
}

impl<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> for Work {
    fn from_row(row: &'r sqlx::postgres::PgRow) -> Result<Self, sqlx::Error> {
        use sqlx::Row;
        Ok(Self {
            id: StageAutomationRunId::from_uuid(row.try_get("id")?),
            business_unit_id: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
            application_id: row.try_get("application_id")?,
            candidate_id: CandidateId::from_uuid(row.try_get("candidate_id")?),
            job_id: JobId::from_uuid(row.try_get("job_id")?),
            to_stage_id: row.try_get("to_stage_id")?,
            automation_id: row.try_get("automation_id")?,
            has_recipient: row.try_get("has_recipient")?,
            assessment: row.try_get("assessment")?,
        })
    }
}

pub(crate) async fn work(tx: &mut TenantTx, transition: Uuid) -> Result<Vec<Work>, DbError> {
    const QUERY: &str = "
SELECT r.id, r.business_unit_id, r.application_id, a.candidate_id, t.job_id,
       t.to_stage_id, r.automation_id, r.recipient_user_id IS NOT NULL AS has_recipient,
       r.automation_json ->> 'type' = 'send_assessment' AS assessment
FROM stage_automation_runs r
JOIN stage_transitions t ON (t.organization_id, t.business_unit_id, t.application_id, t.id) =
                            (r.organization_id, r.business_unit_id, r.application_id, r.transition_id)
JOIN applications a ON (a.organization_id, a.business_unit_id, a.job_id, a.id) =
                        (t.organization_id, t.business_unit_id, t.job_id, t.application_id)
WHERE /*tenant*/r.organization_id = $1 AND r.transition_id = $2
  AND r.status IN ('pending', 'sending')
ORDER BY r.created_at, r.id";
    Ok(sqlx::query_as(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(transition)
        .fetch_all(tx.conn())
        .await?)
}

#[derive(sqlx::FromRow)]
pub(crate) struct Run {
    pub automation_json: Json<Automation>,
    pub recipient_user_id: Option<Uuid>,
    pub attempts: i32,
}

pub(crate) async fn lock_deliverable(
    tx: &mut TenantTx,
    id: StageAutomationRunId,
) -> Result<Option<Run>, DbError> {
    const QUERY: &str = "
SELECT automation_json, recipient_user_id, attempts
FROM stage_automation_runs
WHERE /*tenant*/organization_id = $1 AND id = $2
  AND (status = 'pending' OR (status = 'sending' AND claimed_until <= clock_timestamp()))
FOR UPDATE SKIP LOCKED";
    Ok(sqlx::query_as(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?)
}

pub(crate) async fn unfinished(
    tx: &mut TenantTx,
    id: StageAutomationRunId,
) -> Result<bool, DbError> {
    const QUERY: &str = "SELECT EXISTS (SELECT 1 FROM stage_automation_runs
        WHERE /*tenant*/organization_id=$1 AND id=$2 AND status IN ('pending','sending'))";
    Ok(sqlx::query_scalar(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(id.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

/// The candidate lock serializes the guard with void, correction and erasure.
/// A changed recipient leaves the run pending until the result is eligible again.
pub(crate) async fn source_result(
    tx: &mut TenantTx,
    work: &Work,
    transition: Uuid,
    email: Option<&str>,
) -> Result<Option<(bool, bool)>, DbError> {
    const QUERY: &str = "SELECT voided_at IS NOT NULL,
        recipient_email_sha256 IS NULL OR recipient_email_sha256 IS NOT DISTINCT FROM $5
        FROM assessment_submissions
        WHERE /*tenant*/organization_id=$1 AND business_unit_id=$2 AND application_id=$3
            AND progression_transition_id=$4";
    Ok(sqlx::query_as(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(work.business_unit_id.as_uuid())
        .bind(work.application_id)
        .bind(transition)
        .bind(email.map(crate::assessments::runner::recipient_digest))
        .fetch_optional(tx.conn())
        .await?)
}

pub(crate) async fn latest(tx: &mut TenantTx, work: &Work) -> Result<Option<Uuid>, DbError> {
    const QUERY: &str = "
SELECT id FROM stage_transitions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND application_id = $4
ORDER BY moved_at DESC, id DESC LIMIT 1";
    Ok(sqlx::query_scalar(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(work.business_unit_id.as_uuid())
        .bind(work.job_id.as_uuid())
        .bind(work.application_id)
        .fetch_optional(tx.conn())
        .await?)
}

/// The caller holds the run lock and has checked its attempt budget.
pub(crate) async fn claim(
    tx: &mut TenantTx,
    id: StageAutomationRunId,
    length: Duration,
) -> Result<(Uuid, f64), DbError> {
    const QUERY: &str = "
UPDATE stage_automation_runs
SET status = 'sending', attempts = attempts + 1, claim_token = gen_random_uuid(),
    claimed_until = clock_timestamp() + $3::float8 * interval '1 second'
WHERE /*tenant*/organization_id = $1 AND id = $2
RETURNING claim_token, extract(epoch FROM (claimed_until - clock_timestamp()))::float8";
    Ok(sqlx::query_as(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(id.as_uuid())
        .bind(length.as_secs_f64())
        .fetch_one(tx.conn())
        .await?)
}

/// Ends an unsent run while the caller holds its lock.
pub(crate) async fn end_locked(
    tx: &mut TenantTx,
    id: StageAutomationRunId,
    status: &str,
    outcome: Option<&str>,
    at: Timestamp,
) -> Result<(), DbError> {
    const QUERY: &str = "
UPDATE stage_automation_runs SET status = $3, outcome_code = $4, completed_at = to_timestamp($5::float8 / 1000000),
    claim_token = NULL, claimed_until = NULL
WHERE /*tenant*/organization_id = $1 AND id = $2";
    sqlx::query(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(id.as_uuid())
        .bind(status)
        .bind(outcome)
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) async fn finish(
    tx: &mut TenantTx,
    id: StageAutomationRunId,
    token: Uuid,
    sent: bool,
    at: Timestamp,
) -> Result<bool, DbError> {
    const QUERY: &str = "
UPDATE stage_automation_runs
SET status = CASE WHEN $4 THEN 'sent' WHEN attempts = 5 THEN 'failed' ELSE 'pending' END,
    outcome_code = CASE WHEN NOT $4 AND attempts = 5 THEN 'send_failed' END,
    completed_at = CASE WHEN $4 OR attempts = 5 THEN to_timestamp($5::float8 / 1000000) END,
    claim_token = NULL, claimed_until = NULL
WHERE /*tenant*/organization_id = $1 AND id = $2 AND claim_token = $3 AND status = 'sending'
RETURNING status IN ('sent', 'failed')";
    Ok(sqlx::query_scalar(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(id.as_uuid())
        .bind(token)
        .bind(sent)
        .bind(micros(at))
        .fetch_optional(tx.conn())
        .await?
        .unwrap_or(true))
}

pub(crate) async fn owns_claim(
    tx: &mut TenantTx,
    id: StageAutomationRunId,
    token: Uuid,
) -> Result<bool, DbError> {
    const QUERY: &str = "
SELECT EXISTS (SELECT 1 FROM stage_automation_runs
WHERE /*tenant*/organization_id = $1 AND id = $2 AND claim_token = $3 AND status = 'sending' FOR SHARE)";
    Ok(sqlx::query_scalar(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(id.as_uuid())
        .bind(token)
        .fetch_one(tx.conn())
        .await?)
}

#[derive(sqlx::FromRow)]
pub(crate) struct ErasedRun {
    #[sqlx(try_from = "Uuid")]
    pub id: StageAutomationRunId,
    pub transition_id: Uuid,
    pub automation_id: Uuid,
}

pub(crate) async fn erase(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    at: Timestamp,
) -> Result<Vec<ErasedRun>, DbError> {
    // The caller holds the candidate lock. Preserve the previous sending state for the audit.
    const QUERY: &str = "
WITH affected AS (
    SELECT r.id, r.transition_id, r.automation_id, r.status
    FROM stage_automation_runs r
    JOIN applications a ON (a.organization_id, a.business_unit_id, a.id) =
                            (r.organization_id, r.business_unit_id, r.application_id)
    WHERE /*tenant*/r.organization_id = $1 AND r.business_unit_id = $2 AND a.candidate_id = $3
      AND r.status IN ('pending', 'sending')
    FOR UPDATE OF r
), changed AS (
    UPDATE stage_automation_runs r
    SET status = 'skipped', outcome_code = 'candidate_erased', claim_token = NULL,
        claimed_until = NULL, completed_at = to_timestamp($4::float8 / 1000000)
    FROM affected
    WHERE r.organization_id = $1 AND r.id = affected.id
    RETURNING affected.id, affected.transition_id, affected.automation_id, affected.status
)
SELECT id, transition_id, automation_id FROM changed WHERE status = 'sending'";
    Ok(sqlx::query_as(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(micros(at))
        .fetch_all(tx.conn())
        .await?)
}

#[derive(sqlx::FromRow)]
pub struct RunSummary {
    #[sqlx(try_from = "Uuid")]
    pub id: StageAutomationRunId,
    pub transition_id: Uuid,
    pub automation_id: Uuid,
    pub automation_type: String,
    pub status: String,
    pub outcome_code: Option<String>,
    pub completed_at: Option<i64>,
}

pub async fn summaries(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<Vec<RunSummary>, DbError> {
    const QUERY: &str = "
SELECT id, transition_id, automation_id, automation_json ->> 'type' AS automation_type,
       status, outcome_code, (extract(epoch FROM completed_at) * 1000000)::bigint AS completed_at
FROM stage_automation_runs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
ORDER BY created_at, id";
    Ok(sqlx::query_as(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .fetch_all(tx.conn())
        .await?)
}

/// [`summaries`] of each of `applications` that has a run.
pub async fn summaries_of(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    applications: &[Uuid],
) -> Result<HashMap<Uuid, Vec<RunSummary>>, DbError> {
    #[derive(sqlx::FromRow)]
    struct Row {
        application_id: Uuid,
        #[sqlx(flatten)]
        summary: RunSummary,
    }
    const QUERY: &str = "
SELECT application_id, id, transition_id, automation_id,
       automation_json ->> 'type' AS automation_type, status, outcome_code,
       (extract(epoch FROM completed_at) * 1000000)::bigint AS completed_at
FROM stage_automation_runs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = ANY($3)
ORDER BY application_id, created_at, id";
    let rows: Vec<Row> = sqlx::query_as(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(applications)
        .fetch_all(tx.conn())
        .await?;
    let mut runs: HashMap<Uuid, Vec<RunSummary>> = HashMap::new();
    for row in rows {
        runs.entry(row.application_id)
            .or_default()
            .push(row.summary);
    }
    Ok(runs)
}

/// Organizations with old unfinished runs; each organization is then swept in its own scope.
pub(crate) async fn organizations_due(
    pool: &PgPool,
    cutoff: Timestamp,
) -> Result<Vec<Uuid>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let organizations = sqlx::query_scalar(
        "
SELECT DISTINCT organization_id FROM stage_automation_runs
WHERE created_at <= to_timestamp($1::float8 / 1000000)
  AND (status = 'pending' OR (status = 'sending' AND claimed_until <= clock_timestamp()))
ORDER BY organization_id",
    )
    .bind(micros(cutoff))
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(organizations)
}

pub(crate) async fn due(tx: &mut TenantTx, cutoff: Timestamp) -> Result<Vec<Uuid>, DbError> {
    const QUERY: &str = "
SELECT DISTINCT r.transition_id FROM stage_automation_runs r
WHERE /*tenant*/r.organization_id = $1
  AND r.created_at <= to_timestamp($2::float8 / 1000000)
  AND (r.status = 'pending' OR (r.status = 'sending' AND r.claimed_until <= clock_timestamp()))
ORDER BY r.transition_id";
    Ok(sqlx::query_scalar(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(micros(cutoff))
        .fetch_all(tx.conn())
        .await?)
}
