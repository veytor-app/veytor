//! Fixtures for tests: jobs and openings stored directly, bypassing the drafts API, so a test can
//! put a job or an opening in any status. Enabled with the `test-support` feature.

use sqlx::PgPool;

use crate::ids::{BusinessUnitId, JobApprovalId, JobId, JobOpeningId, OrganizationId, UserId};
use crate::jobs::{JobStatus, OpeningStatus};
use crate::repo::{job_gate, micros};
use crate::tenancy::{SystemTx, TenantTx};

/// Stores a draft job of `business_unit_id`, titled `title`, located in the unit's country and
/// paid in its currency, created by `created_by` at `now`, with one `open` opening. Returns the
/// job's and the opening's IDs.
pub async fn insert_job(
    pool: &PgPool,
    organization_id: OrganizationId,
    business_unit_id: BusinessUnitId,
    created_by: UserId,
    title: &str,
    now: jiff::Timestamp,
) -> (JobId, JobOpeningId) {
    let id = JobId::new();
    let opening = JobOpeningId::new();
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "INSERT INTO jobs (id, organization_id, business_unit_id, title, location_country_code,
             currency, created_by, created_at, updated_at)
         SELECT $1, $2, $3, $4, country_code, currency_code,
             jsonb_build_object('kind', 'user', 'id', $5::text),
             to_timestamp($6::float8 / 1000000), to_timestamp($6::float8 / 1000000)
         FROM business_units WHERE organization_id = $2 AND id = $3",
    )
    .bind(id.as_uuid())
    .bind(organization_id.as_uuid())
    .bind(business_unit_id.as_uuid())
    .bind(title)
    .bind(created_by.to_string())
    .bind(micros(now))
    .execute(tx.conn())
    .await
    .expect("insert job");
    sqlx::query(
        "INSERT INTO job_openings (id, organization_id, business_unit_id, job_id, created_at)
         VALUES ($1, $2, $3, $4, to_timestamp($5::float8 / 1000000))",
    )
    .bind(opening.as_uuid())
    .bind(organization_id.as_uuid())
    .bind(business_unit_id.as_uuid())
    .bind(id.as_uuid())
    .bind(micros(now))
    .execute(tx.conn())
    .await
    .expect("insert job opening");
    tx.commit().await.expect("commit");
    (id, opening)
}

/// Sets a job's status directly, as the approval workflow of a later slice will, with the
/// timestamps its constraints require: `opened_at` for an open or filled job, `closed_at`
/// exactly while closed, `filled_at` exactly while filled. Lets a test put a job in any status.
pub async fn set_job_status(pool: &PgPool, job_id: JobId, status: JobStatus, now: jiff::Timestamp) {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "UPDATE jobs
         SET status = $2,
             opened_at = CASE WHEN $2 IN ('open', 'filled')
                 THEN coalesce(opened_at, to_timestamp($3::float8 / 1000000)) ELSE opened_at END,
             closed_at = CASE WHEN $2 = 'closed' THEN to_timestamp($3::float8 / 1000000) END,
             filled_at = CASE WHEN $2 = 'filled' THEN to_timestamp($3::float8 / 1000000) END
         WHERE id = $1",
    )
    .bind(job_id.as_uuid())
    .bind(status.as_str())
    .bind(micros(now))
    .execute(tx.conn())
    .await
    .expect("set job status");
    tx.commit().await.expect("commit");
}

/// Sets an opening's status directly, with `filled_at` or `cancelled_at` as its constraints
/// require.
pub async fn set_opening_status(
    pool: &PgPool,
    opening_id: JobOpeningId,
    status: OpeningStatus,
    now: jiff::Timestamp,
) {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "UPDATE job_openings
         SET status = $2,
             filled_at = CASE WHEN $2 = 'filled' THEN to_timestamp($3::float8 / 1000000) END,
             cancelled_at = CASE WHEN $2 = 'cancelled' THEN to_timestamp($3::float8 / 1000000) END
         WHERE id = $1",
    )
    .bind(opening_id.as_uuid())
    .bind(status.as_str())
    .bind(micros(now))
    .execute(tx.conn())
    .await
    .expect("set opening status");
    tx.commit().await.expect("commit");
}

/// A job's row lock, held until this value is dropped (which rolls its transaction back).
#[must_use = "the lock ends when this value is dropped"]
pub struct JobLock(#[allow(dead_code)] SystemTx);

impl JobLock {
    /// The PostgreSQL backend that holds the lock, for [`crate::testing::until_waiters_on`].
    pub async fn backend_pid(&mut self) -> i32 {
        sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(self.0.conn())
            .await
            .expect("read the backend")
    }
}

/// Locks job `job_id`'s row as every change to a job does, in a transaction of its own.
pub async fn lock_job(pool: &PgPool, job_id: JobId) -> JobLock {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    let locked = sqlx::query("SELECT id FROM jobs WHERE id = $1 FOR UPDATE")
        .bind(job_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .expect("lock job");
    assert!(locked.is_some(), "no job {job_id}");
    JobLock(tx)
}

/// Holds job `job_id` as background scoring work does (ADR 0005 §1): the job gate shared, then
/// the row `FOR SHARE`.
pub async fn share_job(pool: &PgPool, job_id: JobId) -> JobLock {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    job_gate::share(tx.conn(), job_id).await.expect("the gate");
    let locked = sqlx::query("SELECT id FROM jobs WHERE id = $1 FOR SHARE")
        .bind(job_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .expect("share job");
    assert!(locked.is_some(), "no job {job_id}");
    JobLock(tx)
}

/// Holds only the gate of job `job_id`, shared, and no lock on its row.
pub async fn share_job_gate(pool: &PgPool, job_id: JobId) -> JobLock {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    job_gate::share(tx.conn(), job_id).await.expect("the gate");
    JobLock(tx)
}

/// Asks for the gate of job `job_id`, shared, inside `tx`, as a scoring commit does once it
/// holds its candidate.
pub async fn share_job_gate_in(tx: &mut TenantTx, job_id: JobId) {
    job_gate::share(tx.conn(), job_id).await.expect("the gate");
}

/// Holds only the gate of job `job_id`, exclusive, as a waiting writer does.
pub async fn lock_job_gate(pool: &PgPool, job_id: JobId) -> JobLock {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    job_gate::lock(tx.conn(), job_id).await.expect("the gate");
    JobLock(tx)
}

/// Stores a pending submission of job `job_id` by `submitted_by` at `now`, and puts the job in
/// `pending_approval`, as the workflow does: the headcount is the job's non-cancelled
/// openings, and the pay is the job's. Returns the approval's ID.
pub async fn insert_pending_approval(
    pool: &PgPool,
    job_id: JobId,
    submitted_by: UserId,
    now: jiff::Timestamp,
) -> JobApprovalId {
    let id = JobApprovalId::new();
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::query(
        "INSERT INTO job_approvals (id, organization_id, business_unit_id, job_id, submitted_by,
             submitted_at, headcount, salary_min_cents, salary_max_cents, currency, salary_period,
             rules_version)
         SELECT $1, j.organization_id, j.business_unit_id, j.id,
             jsonb_build_object('kind', 'user', 'id', $2::text),
             to_timestamp($3::float8 / 1000000),
             greatest(1, (SELECT count(*) FROM job_openings o WHERE o.job_id = j.id
                          AND o.status <> 'cancelled')::int),
             j.salary_min_cents, j.salary_max_cents, j.currency, j.salary_period, 'jr1-test'
         FROM jobs j WHERE j.id = $4",
    )
    .bind(id.as_uuid())
    .bind(submitted_by.to_string())
    .bind(micros(now))
    .bind(job_id.as_uuid())
    .execute(tx.conn())
    .await
    .expect("insert approval");
    sqlx::query("UPDATE jobs SET status = 'pending_approval' WHERE id = $1")
        .bind(job_id.as_uuid())
        .execute(tx.conn())
        .await
        .expect("set job pending");
    tx.commit().await.expect("commit");
    id
}
