//! The re-score of a job's applications (resume matching spec §6.8, job calibration spec §6.7,
//! ADR 0011 §5). A run is a row per pair of job versions. Until calibrations ship, the
//! calibration version is 0.

use jiff::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use crate::db::DbError;
use crate::fit::job::{FitJobs, Retry};
use crate::fit::read;
use crate::ids::{BusinessUnitId, JobId, OrganizationId};
use crate::queue::{EvaluateFitInput, RescoreJobInput, ResumeQueue};
use crate::repo::{job_gate, tenant_sql};
use crate::tenancy::{TenantScope, TenantTx};

/// The applications one batch of a fan-out covers.
const BATCH: i64 = 500;

/// The stored evaluations of a job, for a settings change.
const EVALUATED: &str = "\
SELECT a.id FROM applications a
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.job_id = $3
  AND a.id > $4
  AND EXISTS (SELECT 1 FROM application_fit_evaluations e
    WHERE e.organization_id = a.organization_id AND e.business_unit_id = a.business_unit_id
      AND e.application_id = a.id)
ORDER BY a.id LIMIT $5";

/// Every application of a job, from which a calibration keeps those with a scoring parse.
const APPLICATIONS: &str = "\
SELECT id FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND id > $4
ORDER BY id LIMIT $5";

/// Creates the run of a scoring settings save and asks for its fan-out, both in the save's
/// transaction.
pub async fn start_settings_run(
    queue: &dyn ResumeQueue,
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    match_settings_version: i32,
    now: Timestamp,
) -> Result<(), DbError> {
    let input = RescoreJobInput {
        organization_id: tx.organization_id().as_uuid(),
        business_unit_id: unit.as_uuid(),
        job_id: job.as_uuid(),
        calibration_version: 0,
        match_settings_version,
    };
    sqlx::query(
        "INSERT INTO job_rescore_runs (organization_id, business_unit_id, job_id,
             calibration_version, match_settings_version, reason, created_at)
         VALUES ($1, $2, $3, $4, $5, 'match_settings', to_timestamp($6::float8 / 1000000))",
    )
    .bind(input.organization_id)
    .bind(input.business_unit_id)
    .bind(input.job_id)
    .bind(input.calibration_version)
    .bind(input.match_settings_version)
    .bind(now.as_microsecond() as f64)
    .execute(tx.conn())
    .await?;
    queue.rescore_job(tx.conn(), &input, &run_key(&input)).await
}

/// `rescore_job_fit`: pages the run's cohort and enqueues one child per application. Each batch
/// is one transaction that moves the run's cursor by compare-and-set, so a replay goes on where
/// the last committed batch ended. It writes no evaluation.
pub async fn enqueue_fanout(jobs: &FitJobs, input: RescoreJobInput) -> Result<(), Retry> {
    while batch(jobs, &input).await? {}
    Ok(())
}

/// One batch. `false` when the run has nothing more for this task.
async fn batch(jobs: &FitJobs, input: &RescoreJobInput) -> Result<bool, Retry> {
    let organization = OrganizationId::from_uuid(input.organization_id);
    let unit = BusinessUnitId::from_uuid(input.business_unit_id);
    let mut tx = TenantTx::begin_guarded(
        &jobs.pool,
        &TenantScope::new(organization),
        jobs.lock_timeout,
    )
    .await?;
    job_gate::share(tx.conn(), JobId::from_uuid(input.job_id)).await?;
    let version: Option<i32> = sqlx::query_scalar(&tenant_sql(
        "SELECT match_settings_version FROM jobs
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
         FOR SHARE",
    ))
    .bind(input.organization_id)
    .bind(input.business_unit_id)
    .bind(input.job_id)
    .fetch_optional(tx.conn())
    .await?;
    if version != Some(input.match_settings_version) || input.calibration_version != 0 {
        return Ok(false);
    }
    let Some(run) = sqlx::query(&tenant_sql(
        "SELECT reason, cursor FROM job_rescore_runs
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
           AND calibration_version = $4 AND match_settings_version = $5 AND completed_at IS NULL",
    ))
    .bind(input.organization_id)
    .bind(input.business_unit_id)
    .bind(input.job_id)
    .bind(input.calibration_version)
    .bind(input.match_settings_version)
    .fetch_optional(tx.conn())
    .await?
    else {
        return Ok(false);
    };
    let settings_run = run.try_get::<&str, _>("reason")? == "match_settings";
    let cursor: Option<Uuid> = run.try_get("cursor")?;
    let page: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(if settings_run {
        EVALUATED
    } else {
        APPLICATIONS
    }))
    .bind(input.organization_id)
    .bind(input.business_unit_id)
    .bind(input.job_id)
    .bind(cursor.unwrap_or(Uuid::nil()))
    .bind(BATCH)
    .fetch_all(tx.conn())
    .await?;
    let now = jobs.clock.now();
    let cohort = if settings_run {
        page.clone()
    } else {
        read::subjects(&mut tx, &jobs.keys, unit, &page, now)
            .await?
            .iter()
            .filter(|subject| subject.eligible().is_some())
            .map(|subject| subject.application)
            .collect()
    };
    let child = |application| EvaluateFitInput {
        organization_id: input.organization_id,
        business_unit_id: input.business_unit_id,
        application_id: application,
        in_bulk: true,
    };
    if settings_run {
        let children: Vec<_> = cohort
            .into_iter()
            .map(|application| (child(application), child_key(application, input)))
            .collect();
        if !children.is_empty() {
            jobs.queue
                .rescore_applications(tx.conn(), &children)
                .await?;
        }
    } else {
        for application in cohort {
            jobs.queue
                .evaluate_fit(tx.conn(), &child(application))
                .await?;
        }
    }
    let done = i64::try_from(page.len()).unwrap_or(BATCH) < BATCH;
    let moved = sqlx::query(&tenant_sql(
        "UPDATE job_rescore_runs SET cursor = $6,
             completed_at = CASE WHEN $7 THEN to_timestamp($8::float8 / 1000000) END
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
           AND calibration_version = $4 AND match_settings_version = $5
           AND completed_at IS NULL AND cursor IS NOT DISTINCT FROM $9",
    ))
    .bind(input.organization_id)
    .bind(input.business_unit_id)
    .bind(input.job_id)
    .bind(input.calibration_version)
    .bind(input.match_settings_version)
    .bind(page.last().copied().or(cursor))
    .bind(done)
    .bind(now.as_microsecond() as f64)
    .bind(cursor)
    .execute(tx.conn())
    .await?
    .rows_affected();
    // Another task moved the cursor: dropping the transaction takes this batch's tasks back.
    if moved == 0 {
        return Ok(false);
    }
    tx.commit().await?;
    Ok(!done)
}

/// The live key of one application's child in a run.
pub(super) fn child_key(application: Uuid, input: &RescoreJobInput) -> String {
    format!(
        "{application}:{}:{}",
        input.match_settings_version, input.calibration_version
    )
}

/// The live key of a run's fan-out and of its recovery pass.
pub(super) fn run_key(input: &RescoreJobInput) -> String {
    format!(
        "{}:{}:{}:{}",
        input.organization_id,
        input.job_id,
        input.calibration_version,
        input.match_settings_version
    )
}
