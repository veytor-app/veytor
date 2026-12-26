//! `job_approvals`, and the writes of the job and opening statuses (job requisitions spec §5.4,
//! §7.4, §7.5; ADR 0005 §1).
//!
//! The functions that change `jobs.status`, `job_openings.status`, or `job_approvals.decision`
//! are private to [`crate::jobs::workflow`], including its opening transitions. Every write names
//! the status it expects in its `WHERE` clause, so even a caller that forgot the row lock cannot
//! make a transition from a status it did not check. The reads are public.
//!
//! Every query filters on the transaction's organization and the job's business unit (REL-01),
//! except `PRINCIPAL_NAMES`: users and API keys belong to the organization, not to a business
//! unit, so it filters on the organization only.

use std::fmt;

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{ApiKeyId, BusinessUnitId, JobApprovalId, JobId, JobOpeningId, UserId};
use crate::jobs::{ApprovalDecision, JobStatus, OpeningStatus, SalaryPeriod};
use crate::repo::candidates::CreatedBy;
use crate::repo::jobs::Opening;
use crate::repo::{from_micros, micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

/// One submission of a job for approval, and its decision (spec §5.4).
#[derive(Clone, PartialEq, Eq)]
pub struct JobApproval {
    pub id: JobApprovalId,
    pub job_id: JobId,
    pub submitted_by: CreatedBy,
    pub submitted_at: Timestamp,
    pub headcount: u32,
    pub salary_min_cents: Option<i64>,
    pub salary_max_cents: Option<i64>,
    pub currency: String,
    pub salary_period: Option<SalaryPeriod>,
    pub rules_version: String,
    pub warning_rule_ids: Vec<String>,
    /// `None` while the approval is pending.
    pub decision: Option<ApprovalDecision>,
    pub decided_by: Option<CreatedBy>,
    pub decided_at: Option<Timestamp>,
    /// The approver's reason: staff free text.
    pub comment: Option<String>,
    /// An owner approved their own submission (spec §7.4, Q1).
    pub self_approved: bool,
}

impl fmt::Debug for JobApproval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The comment is staff free text: it never appears (spec §4).
        f.debug_struct("JobApproval")
            .field("id", &self.id)
            .field("job_id", &self.job_id)
            .field("decision", &self.decision)
            .field("self_approved", &self.self_approved)
            .finish_non_exhaustive()
    }
}

/// What a submission records (spec §5.4).
#[derive(Debug, Clone)]
pub(super) struct NewApproval {
    pub id: JobApprovalId,
    pub submitted_by: CreatedBy,
    pub headcount: u32,
    pub salary_min_cents: Option<i64>,
    pub salary_max_cents: Option<i64>,
    pub currency: String,
    pub salary_period: Option<SalaryPeriod>,
    pub rules_version: String,
    pub warning_rule_ids: Vec<String>,
}

macro_rules! approval_columns {
    () => {
        "id, job_id, submitted_by::text AS submitted_by,
       (extract(epoch FROM submitted_at) * 1000000)::bigint AS submitted_at,
       headcount, salary_min_cents, salary_max_cents, currency, salary_period, rules_version,
       warning_rule_ids, decision, decided_by::text AS decided_by,
       (extract(epoch FROM decided_at) * 1000000)::bigint AS decided_at, comment, self_approved"
    };
}

const PENDING: &str = concat!(
    "SELECT ",
    approval_columns!(),
    "
FROM job_approvals
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND decision IS NULL
FOR UPDATE"
);

const PENDING_OF_JOBS: &str = concat!(
    "SELECT ",
    approval_columns!(),
    "
FROM job_approvals
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = ANY($3)
  AND decision IS NULL"
);

const LIST_APPROVALS: &str = concat!(
    "SELECT ",
    approval_columns!(),
    "
FROM job_approvals
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
ORDER BY submitted_at DESC, id DESC"
);

/// The names of the users (`$2`) and API keys (`$3`) of the organization, in one read. A
/// deactivated user and a revoked key keep theirs.
const PRINCIPAL_NAMES: &str = "\
SELECT FALSE AS is_api_key, id, display_name AS name FROM users
WHERE /*tenant*/organization_id = $1 AND id = ANY($2)
UNION ALL
SELECT TRUE AS is_api_key, id, name FROM api_keys
WHERE /*tenant*/organization_id = $1 AND id = ANY($3)";

const INSERT_APPROVAL: &str = "\
INSERT INTO job_approvals (
    id, organization_id, business_unit_id, job_id, submitted_by, submitted_at, headcount,
    salary_min_cents, salary_max_cents, currency, salary_period, rules_version, warning_rule_ids
)
VALUES ($4, $1, $2, $3, $5::jsonb, to_timestamp($6::float8 / 1000000), $7, $8, $9, $10, $11,
        $12, $13)";

const DECIDE_APPROVAL: &str = "\
UPDATE job_approvals
SET decision = $5, decided_by = $6::jsonb, decided_at = to_timestamp($7::float8 / 1000000),
    comment = $8, self_approved = $9
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND id = $4
  AND decision IS NULL";

/// The job row's status change. `opened_at` is set by an approval and kept otherwise;
/// `closed_at` and `filled_at` are set exactly while the new status is `closed` or `filled`.
const SET_JOB_STATUS: &str = "\
UPDATE jobs
SET status = $5,
    opened_at = CASE WHEN $6 THEN to_timestamp($7::float8 / 1000000) ELSE opened_at END,
    closed_at = CASE WHEN $5 = 'closed' THEN to_timestamp($7::float8 / 1000000) END,
    filled_at = CASE WHEN $5 = 'filled' THEN to_timestamp($7::float8 / 1000000) END,
    updated_at = to_timestamp($7::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND status = $4";

const LOCK_OPENINGS: &str = "\
SELECT id, job_id, status, to_char(target_start_date, 'YYYY-MM-DD') AS target_start_date,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM filled_at) * 1000000)::bigint AS filled_at,
       (extract(epoch FROM cancelled_at) * 1000000)::bigint AS cancelled_at
FROM job_openings
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
ORDER BY id
FOR UPDATE";

const SET_OPENING_STATUS: &str = "\
UPDATE job_openings
SET status = $6,
    filled_at = CASE WHEN $6 = 'filled' THEN to_timestamp($7::float8 / 1000000) END,
    cancelled_at = CASE WHEN $6 = 'cancelled' THEN to_timestamp($7::float8 / 1000000) END
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND id = $4
  AND status = $5";

/// Cancels every `open` opening of a job (a closed job has none).
const CANCEL_OPEN_OPENINGS: &str = "\
UPDATE job_openings
SET status = 'cancelled', cancelled_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND status = 'open'";

/// The queries of this module, for the REL-01 test.
pub const UNIT_QUERIES: [&str; 9] = [
    PENDING,
    PENDING_OF_JOBS,
    LIST_APPROVALS,
    INSERT_APPROVAL,
    DECIDE_APPROVAL,
    SET_JOB_STATUS,
    LOCK_OPENINGS,
    SET_OPENING_STATUS,
    CANCEL_OPEN_OPENINGS,
];

#[derive(Debug, thiserror::Error)]
#[error("{0} holds a value this build does not know")]
struct UnknownValue(&'static str);

fn unknown(column: &'static str) -> DbError {
    DbError::Query(Box::new(UnknownValue(column)))
}

fn read_approval(row: PgRow) -> Result<JobApproval, DbError> {
    let text = |column: &'static str| -> Result<String, DbError> { Ok(row.try_get(column)?) };
    let period: Option<String> = row.try_get("salary_period")?;
    let decision: Option<String> = row.try_get("decision")?;
    let decided_by: Option<String> = row.try_get("decided_by")?;
    let decided_at: Option<i64> = row.try_get("decided_at")?;
    let headcount: i32 = row.try_get("headcount")?;
    Ok(JobApproval {
        id: JobApprovalId::from_uuid(row.try_get("id")?),
        job_id: JobId::from_uuid(row.try_get("job_id")?),
        submitted_by: CreatedBy::staff_from_json(&text("submitted_by")?)
            .ok_or_else(|| unknown("job_approvals.submitted_by"))?,
        submitted_at: from_micros(row.try_get("submitted_at")?),
        headcount: u32::try_from(headcount).map_err(|_| unknown("job_approvals.headcount"))?,
        salary_min_cents: row.try_get("salary_min_cents")?,
        salary_max_cents: row.try_get("salary_max_cents")?,
        currency: text("currency")?,
        salary_period: period
            .map(|p| SalaryPeriod::parse(&p).ok_or_else(|| unknown("job_approvals.salary_period")))
            .transpose()?,
        rules_version: text("rules_version")?,
        warning_rule_ids: row.try_get("warning_rule_ids")?,
        decision: decision
            .map(|d| ApprovalDecision::parse(&d).ok_or_else(|| unknown("job_approvals.decision")))
            .transpose()?,
        decided_by: decided_by
            .map(|d| {
                CreatedBy::staff_from_json(&d).ok_or_else(|| unknown("job_approvals.decided_by"))
            })
            .transpose()?,
        decided_at: decided_at.map(from_micros),
        comment: row.try_get("comment")?,
        self_approved: row.try_get("self_approved")?,
    })
}

/// The pending approval of `job`, locking its row. At most one exists.
pub(super) async fn lock_pending(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Option<JobApproval>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(PENDING))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(read_approval).transpose()
}

/// The pending approvals of `jobs` (each of `unit`): at most one per job.
pub async fn pending_of(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    jobs: &[JobId],
) -> Result<Vec<JobApproval>, DbError> {
    let organization_id = tx.organization_id();
    let ids: Vec<Uuid> = jobs.iter().map(|id| id.as_uuid()).collect();
    let rows = sqlx::query(&tenant_sql(PENDING_OF_JOBS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(ids)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read_approval).collect()
}

/// Every approval of `job`, newest first.
pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Vec<JobApproval>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LIST_APPROVALS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read_approval).collect()
}

/// The display name of each of `principals` found in the organization: a user's name or an API
/// key's name. A principal with no such record has no entry.
pub async fn principal_names(
    tx: &mut TenantTx,
    principals: &[CreatedBy],
) -> Result<Vec<(CreatedBy, String)>, DbError> {
    let organization_id = tx.organization_id();
    let mut users: Vec<Uuid> = Vec::new();
    let mut keys: Vec<Uuid> = Vec::new();
    for principal in principals {
        match principal {
            CreatedBy::User(id) => users.push(id.as_uuid()),
            CreatedBy::ApiKey(id) => keys.push(id.as_uuid()),
            CreatedBy::Candidate(_) => {}
        }
    }
    let rows = sqlx::query(&tenant_sql(PRINCIPAL_NAMES))
        .bind(organization_id.as_uuid())
        .bind(users)
        .bind(keys)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter()
        .map(|row| {
            let id: Uuid = row.try_get("id")?;
            let principal = if row.try_get("is_api_key")? {
                CreatedBy::ApiKey(ApiKeyId::from_uuid(id))
            } else {
                CreatedBy::User(UserId::from_uuid(id))
            };
            Ok((principal, row.try_get("name")?))
        })
        .collect()
}

/// Records a submission of `job` at `now`: a pending approval.
pub(super) async fn insert_approval(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    approval: &NewApproval,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    record_query(INSERT_APPROVAL);
    sqlx::query(INSERT_APPROVAL)
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(approval.id.as_uuid())
        .bind(approval.submitted_by.to_json())
        .bind(micros(now))
        .bind(i32::try_from(approval.headcount).unwrap_or(i32::MAX))
        .bind(approval.salary_min_cents)
        .bind(approval.salary_max_cents)
        .bind(&approval.currency)
        .bind(approval.salary_period.map(SalaryPeriod::as_str))
        .bind(&approval.rules_version)
        .bind(&approval.warning_rule_ids)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Records the decision on the pending approval `id` of `job`. Whether a row changed.
#[allow(clippy::too_many_arguments)]
pub(super) async fn decide(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    id: JobApprovalId,
    decision: ApprovalDecision,
    by: CreatedBy,
    comment: Option<&str>,
    self_approved: bool,
    now: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(DECIDE_APPROVAL))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(id.as_uuid())
        .bind(decision.as_str())
        .bind(by.to_json())
        .bind(micros(now))
        .bind(comment)
        .bind(self_approved)
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Moves `job` of `unit` from status `from` to `to` at `now`; `approved` sets `opened_at`.
/// Whether a row changed: `false` means the status was not `from`, which cannot happen while
/// the caller holds the row lock.
pub(super) async fn set_job_status(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    from: JobStatus,
    to: JobStatus,
    approved: bool,
    now: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(SET_JOB_STATUS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(from.as_str())
        .bind(to.as_str())
        .bind(approved)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// The openings of `job`, locking their rows in `id` order (after the job row).
pub(super) async fn lock_openings(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Vec<Opening>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LOCK_OPENINGS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter()
        .map(crate::repo::jobs::read_opening)
        .collect()
}

/// Moves opening `id` of `job` from `from` to `to` at `now`. Whether a row changed.
pub(super) async fn set_opening_status(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    id: JobOpeningId,
    from: OpeningStatus,
    to: OpeningStatus,
    now: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(SET_OPENING_STATUS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(id.as_uuid())
        .bind(from.as_str())
        .bind(to.as_str())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Cancels every `open` opening of `job` at `now`. How many.
pub(super) async fn cancel_open_openings(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    now: Timestamp,
) -> Result<u64, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(CANCEL_OPEN_OPENINGS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected())
}
