//! Re-score recovery (job calibration spec §6.7, ADR 0011 §5). A fan-out whose batches all
//! committed can still leave an application without a score, so the sweep runs a pass for each
//! due run: it enqueues what is outstanding, at most three times for the same evidence, and
//! records what is left.

use std::collections::{HashMap, HashSet};

use jiff::ToSpan;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::rescore::{child_key, run_key};
use crate::ai::Clock;
use crate::db::DbError;
use crate::fit::job::{FitJobs, Retry};
use crate::fit::read;
use crate::ids::{BusinessUnitId, JobId, OrganizationId};
use crate::queue::{EVALUATE_FIT_QUEUE, EvaluateFitInput, RescoreJobInput, ResumeQueue};
use crate::repo::{job_gate, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// The applications of one page of a pass.
const PAGE: i64 = 500;
/// The evaluations one evidence of one application is enqueued for.
const ATTEMPTS: i16 = 3;
/// The failed passes after which a run ends.
const FAILED_PASSES: i32 = 3;
/// The time between two passes of a run, in minutes.
const SPACING_MINUTES: i64 = 15;

/// The runs of the jobs' current versions that wait for a fan-out or are due for a pass.
const DUE: &str = "\
SELECT r.organization_id, r.business_unit_id, r.job_id, r.calibration_version,
  r.match_settings_version, r.completed_at IS NULL AS unfinished
FROM job_rescore_runs r
JOIN jobs j ON j.organization_id = r.organization_id
  AND j.business_unit_id = r.business_unit_id AND j.id = r.job_id
  AND j.match_settings_version = r.match_settings_version
WHERE r.calibration_version = 0
  AND ((r.completed_at IS NULL AND r.created_at <= to_timestamp($1::float8 / 1000000))
    OR (j.status = 'open' AND r.incomplete_at IS NULL
      AND (r.outstanding_count IS NULL OR r.outstanding_count > 0)
      AND coalesce(greatest(r.last_recovery_at, r.last_recovery_started_at), r.completed_at)
          <= to_timestamp($1::float8 / 1000000)))";

const RUN: &str = "\
SELECT evidence_revision, pending_recovery_revision, unsettled_recovery_passes,
  completed_at IS NOT NULL AS fanned_out, incomplete_at IS NOT NULL AS ended
FROM job_rescore_runs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND calibration_version = $4 AND match_settings_version = $5
FOR UPDATE";

const PAGE_OF_JOB: &str = "\
SELECT id FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND id > $4
ORDER BY id LIMIT $5";

const LIVE: &str = "\
SELECT input -> 'step_input' ->> 'application_id' FROM underway.task
WHERE task_queue_name = $1 AND state IN ('pending', 'in_progress')
  AND input -> 'step_input' ->> 'organization_id' = $2::uuid::text
  AND input -> 'step_input' ->> 'application_id' = ANY($3::uuid[]::text[])";

/// `reconcile_rescore_runs`: asks again for the fan-out of a run that stopped short, and for a
/// recovery pass of each due run. A live task of the run absorbs either.
pub async fn reconcile_rescore_runs(
    pool: &PgPool,
    queue: &dyn ResumeQueue,
    clock: &dyn Clock,
) -> Result<(), DbError> {
    let cutoff = clock
        .now()
        .checked_sub(SPACING_MINUTES.minutes())
        .map_err(|_| DbError::Query("the recovery cutoff is out of range".into()))?;
    let mut tx = SystemTx::begin(pool).await?;
    let rows = sqlx::query(DUE)
        .bind(cutoff.as_microsecond() as f64)
        .fetch_all(tx.conn())
        .await?;
    for row in &rows {
        let input = RescoreJobInput {
            organization_id: row.try_get("organization_id")?,
            business_unit_id: row.try_get("business_unit_id")?,
            job_id: row.try_get("job_id")?,
            calibration_version: row.try_get("calibration_version")?,
            match_settings_version: row.try_get("match_settings_version")?,
        };
        if row.try_get("unfinished")? {
            queue
                .rescore_job(tx.conn(), &input, &run_key(&input))
                .await?;
        } else {
            queue
                .recover_rescore_run(tx.conn(), &input, &run_key(&input))
                .await?;
        }
    }
    tx.commit().await
}

/// An application the run still owes a score, and the evidence it would be scored from.
struct Outstanding {
    application: Uuid,
    candidate: Uuid,
    evidence: [u8; 32],
}

/// The run row of a pass, locked after its job.
struct Run {
    revision: i32,
    pending: Option<i32>,
    failed_passes: i32,
    fanned_out: bool,
    ended: bool,
}

/// Locks the job and then the run. `None` when the job left `open` or either version moved.
async fn lock_run(tx: &mut TenantTx, input: &RescoreJobInput) -> Result<Option<Run>, DbError> {
    job_gate::share(tx.conn(), JobId::from_uuid(input.job_id)).await?;
    let job: Option<(String, i32)> = sqlx::query_as(&tenant_sql(
        "SELECT status, match_settings_version FROM jobs
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
         FOR SHARE",
    ))
    .bind(input.organization_id)
    .bind(input.business_unit_id)
    .bind(input.job_id)
    .fetch_optional(tx.conn())
    .await?;
    let current = job.is_some_and(|(status, version)| {
        status == "open" && version == input.match_settings_version
    }) && input.calibration_version == 0;
    if !current {
        return Ok(None);
    }
    let Some(row) = sqlx::query(&tenant_sql(RUN))
        .bind(input.organization_id)
        .bind(input.business_unit_id)
        .bind(input.job_id)
        .bind(input.calibration_version)
        .bind(input.match_settings_version)
        .fetch_optional(tx.conn())
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(Run {
        revision: row.try_get("evidence_revision")?,
        pending: row.try_get("pending_recovery_revision")?,
        failed_passes: row.try_get("unsettled_recovery_passes")?,
        fanned_out: row.try_get("fanned_out")?,
        ended: row.try_get("ended")?,
    }))
}

/// Ends a run whose passes failed to settle. `$6` is the number of failed passes, `$7` now.
const GIVE_UP: &str = "\
UPDATE job_rescore_runs SET unsettled_recovery_passes = $6, pending_recovery_revision = NULL,
  incomplete_at = to_timestamp($7::float8 / 1000000), incomplete_reason = 'settlement_failed'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND calibration_version = $4 AND match_settings_version = $5";

const START_PASS: &str = "\
UPDATE job_rescore_runs SET unsettled_recovery_passes = $6, pending_recovery_revision = $7,
  last_recovery_started_at = to_timestamp($8::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND calibration_version = $4 AND match_settings_version = $5";

const FAIL_PASS: &str = "\
UPDATE job_rescore_runs SET unsettled_recovery_passes = unsettled_recovery_passes + 1,
  pending_recovery_revision = NULL
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND calibration_version = $4 AND match_settings_version = $5";

/// `$6` is the outstanding count, `$7` now, `$8` whether the run gives up.
const SETTLE: &str = "\
UPDATE job_rescore_runs SET outstanding_count = $6,
  last_recovery_at = to_timestamp($7::float8 / 1000000), pending_recovery_revision = NULL,
  unsettled_recovery_passes = 0,
  incomplete_at = CASE WHEN $8 THEN to_timestamp($7::float8 / 1000000) END,
  incomplete_reason = CASE WHEN $8 THEN 'attempts_exhausted' END
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND calibration_version = $4 AND match_settings_version = $5";

/// The query of `statement` with the run's key as `$1` to `$5`.
fn on_run<'q>(
    statement: &'q str,
    input: &RescoreJobInput,
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    sqlx::query(statement)
        .bind(input.organization_id)
        .bind(input.business_unit_id)
        .bind(input.job_id)
        .bind(input.calibration_version)
        .bind(input.match_settings_version)
}

async fn begin(jobs: &FitJobs, input: &RescoreJobInput) -> Result<TenantTx, DbError> {
    TenantTx::begin_guarded(&jobs.pool, &scope(input), jobs.lock_timeout).await
}

fn scope(input: &RescoreJobInput) -> TenantScope {
    TenantScope::new(OrganizationId::from_uuid(input.organization_id))
}

/// The outstanding applications among `applications`: eligible for scoring, with no current
/// evaluation. Both rules are those of every read.
async fn outstanding(
    tx: &mut TenantTx,
    jobs: &FitJobs,
    input: &RescoreJobInput,
    applications: &[Uuid],
) -> Result<Vec<Outstanding>, Retry> {
    let unit = BusinessUnitId::from_uuid(input.business_unit_id);
    let Some(job) = read::jobs(tx, unit, &[input.job_id])
        .await?
        .remove(&input.job_id)
    else {
        return Ok(Vec::new());
    };
    let support = jobs
        .gateway
        .embedding_support(tx, false)
        .await
        .map_err(|_| Retry)?;
    let subjects = read::subjects(tx, &jobs.keys, unit, applications, jobs.clock.now()).await?;
    let evaluations = read::evaluations(tx, unit, applications).await?;
    Ok(subjects
        .iter()
        .filter_map(|subject| {
            let (parse, grant) = subject.eligible()?;
            let current = evaluations
                .get(&subject.application)
                .is_some_and(|stored| stored.is_current(subject, &job, &support));
            let mut evidence = Sha256::new();
            evidence.update(b"talvoro.rescore-evidence.v1\0");
            evidence.update(parse.as_bytes());
            evidence.update(grant.as_bytes());
            evidence.update(job.criteria_digest);
            (!current).then(|| Outstanding {
                application: subject.application,
                candidate: subject.candidate,
                evidence: evidence.finalize().into(),
            })
        })
        .collect())
}

async fn page_of_job(
    tx: &mut TenantTx,
    input: &RescoreJobInput,
    after: Uuid,
) -> Result<Vec<Uuid>, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(PAGE_OF_JOB))
        .bind(input.organization_id)
        .bind(input.business_unit_id)
        .bind(input.job_id)
        .bind(after)
        .bind(PAGE)
        .fetch_all(tx.conn())
        .await?)
}

/// The applications among `applications` that have a task of `queue` queued or running.
pub(super) async fn live(
    tx: &mut TenantTx,
    queue: &str,
    organization_id: Uuid,
    applications: &[Uuid],
) -> Result<HashSet<Uuid>, DbError> {
    let found: Vec<String> = sqlx::query_scalar(LIVE)
        .bind(queue)
        .bind(organization_id)
        .bind(applications)
        .fetch_all(tx.conn())
        .await?;
    Ok(found.iter().filter_map(|id| id.parse().ok()).collect())
}

/// `recover_calibration_rescore_run`: one pass. The queue runs it once; a failed pass is counted
/// here and only the sweep starts the next one.
pub async fn recover(jobs: &FitJobs, input: RescoreJobInput) -> Result<(), Retry> {
    let Some(revision) = start_pass(jobs, &input).await? else {
        return Ok(());
    };
    let pass = async {
        enqueue_outstanding(jobs, &input, revision).await?;
        settle(jobs, &input, revision).await
    };
    let result = pass.await;
    if result.is_err() {
        fail_pass(jobs, &input, revision).await?;
    }
    result
}

/// Records the start of a pass and returns the evidence revision it is pinned to.
async fn start_pass(jobs: &FitJobs, input: &RescoreJobInput) -> Result<Option<i32>, Retry> {
    let mut tx = begin(jobs, input).await?;
    let Some(run) = lock_run(&mut tx, input).await? else {
        return Ok(None);
    };
    if !run.fanned_out || run.ended {
        return Ok(None);
    }
    let now = jobs.clock.now();
    // A marker left by a process that stopped: its task is over, since this one holds the key.
    let failed_passes = run.failed_passes + i32::from(run.pending == Some(run.revision));
    if failed_passes >= FAILED_PASSES {
        on_run(&tenant_sql(GIVE_UP), input)
            .bind(failed_passes)
            .bind(now.as_microsecond() as f64)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
        tracing::warn!(
            job_id = %input.job_id,
            calibration_version = input.calibration_version,
            match_settings_version = input.match_settings_version,
            reason = "settlement_failed",
            "a re-score run ended incomplete"
        );
        return Ok(None);
    }
    on_run(&tenant_sql(START_PASS), input)
        .bind(failed_passes)
        .bind(run.revision)
        .bind(now.as_microsecond() as f64)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(Some(run.revision))
}

/// Charges one failed pass, unless newer evidence or a newer run superseded it.
async fn fail_pass(jobs: &FitJobs, input: &RescoreJobInput, revision: i32) -> Result<(), Retry> {
    let mut tx = begin(jobs, input).await?;
    let run = lock_run(&mut tx, input).await?;
    if run.is_some_and(|run| run.revision == revision && run.pending == Some(revision)) {
        on_run(&tenant_sql(FAIL_PASS), input)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    Ok(())
}

async fn enqueue_outstanding(
    jobs: &FitJobs,
    input: &RescoreJobInput,
    revision: i32,
) -> Result<(), Retry> {
    let mut after = Uuid::nil();
    loop {
        let mut read = begin(jobs, input).await?;
        let page = page_of_job(&mut read, input, after).await?;
        let Some(&last) = page.last() else {
            return Ok(());
        };
        after = last;
        let found = outstanding(&mut read, jobs, input, &page).await?;
        drop(read);
        if !found.is_empty() && !charge_page(jobs, input, revision, &found).await? {
            return Ok(());
        }
    }
}

/// Enqueues and charges one page in one transaction. `false` when the pass is superseded.
async fn charge_page(
    jobs: &FitJobs,
    input: &RescoreJobInput,
    revision: i32,
    found: &[Outstanding],
) -> Result<bool, Retry> {
    let mut tx = begin(jobs, input).await?;
    let candidates: Vec<Uuid> = found.iter().map(|one| one.candidate).collect();
    // Candidates, then the job, then the run (ADR 0008 §3): an erasure waits or runs first.
    let locked: HashSet<Uuid> = sqlx::query_scalar(&tenant_sql(
        "SELECT id FROM candidates
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)
         ORDER BY id FOR SHARE",
    ))
    .bind(input.organization_id)
    .bind(input.business_unit_id)
    .bind(&candidates)
    .fetch_all(tx.conn())
    .await?
    .into_iter()
    .collect();
    let run = lock_run(&mut tx, input).await?;
    if !run.is_some_and(|run| run.revision == revision && run.pending == Some(revision)) {
        return Ok(false);
    }
    let discovered: Vec<Uuid> = found.iter().map(|one| one.application).collect();
    let still = outstanding(&mut tx, jobs, input, &discovered).await?;
    let running = live(
        &mut tx,
        EVALUATE_FIT_QUEUE,
        input.organization_id,
        &discovered,
    )
    .await?;
    for one in still.iter().filter(|one| locked.contains(&one.candidate)) {
        sqlx::query(
            "INSERT INTO job_rescore_recovery_attempts (organization_id, business_unit_id,
                 job_id, calibration_version, match_settings_version, application_id,
                 evidence_key)
             VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
        )
        .bind(input.organization_id)
        .bind(input.business_unit_id)
        .bind(input.job_id)
        .bind(input.calibration_version)
        .bind(input.match_settings_version)
        .bind(one.application)
        .bind(&one.evidence[..])
        .execute(tx.conn())
        .await?;
        let attempts: i16 = sqlx::query_scalar(&tenant_sql(
            "SELECT attempts FROM job_rescore_recovery_attempts
             WHERE /*tenant*/organization_id = $1 AND job_id = $2 AND calibration_version = $3
               AND match_settings_version = $4 AND application_id = $5 AND evidence_key = $6
             FOR UPDATE",
        ))
        .bind(input.organization_id)
        .bind(input.job_id)
        .bind(input.calibration_version)
        .bind(input.match_settings_version)
        .bind(one.application)
        .bind(&one.evidence[..])
        .fetch_one(tx.conn())
        .await?;
        if attempts >= ATTEMPTS || running.contains(&one.application) {
            continue;
        }
        let task = EvaluateFitInput {
            organization_id: input.organization_id,
            business_unit_id: input.business_unit_id,
            application_id: one.application,
        };
        let key = child_key(one.application, input);
        if !jobs
            .queue
            .evaluate_fit_if_absent(tx.conn(), &task, &key)
            .await?
        {
            continue;
        }
        sqlx::query(&tenant_sql(
            "UPDATE job_rescore_recovery_attempts SET attempts = attempts + 1
             WHERE /*tenant*/organization_id = $1 AND job_id = $2 AND calibration_version = $3
               AND match_settings_version = $4 AND application_id = $5 AND evidence_key = $6",
        ))
        .bind(input.organization_id)
        .bind(input.job_id)
        .bind(input.calibration_version)
        .bind(input.match_settings_version)
        .bind(one.application)
        .bind(&one.evidence[..])
        .execute(tx.conn())
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// What one snapshot of the whole cohort says.
struct Snapshot {
    outstanding: i64,
    exhausted: bool,
    running: bool,
}

/// Reads the whole outstanding set in one snapshot and no lock.
async fn cohort(jobs: &FitJobs, input: &RescoreJobInput) -> Result<Snapshot, Retry> {
    let mut tx = TenantTx::begin_read_snapshot(&jobs.pool, &scope(input)).await?;
    let mut snapshot = Snapshot {
        outstanding: 0,
        exhausted: true,
        running: false,
    };
    let mut after = Uuid::nil();
    loop {
        let page = page_of_job(&mut tx, input, after).await?;
        let Some(&last) = page.last() else {
            return Ok(snapshot);
        };
        after = last;
        let found = outstanding(&mut tx, jobs, input, &page).await?;
        if found.is_empty() {
            continue;
        }
        let ids: Vec<Uuid> = found.iter().map(|one| one.application).collect();
        let attempts: HashMap<(Uuid, Vec<u8>), i16> = sqlx::query(&tenant_sql(
            "SELECT application_id, evidence_key, attempts FROM job_rescore_recovery_attempts
             WHERE /*tenant*/organization_id = $1 AND job_id = $2 AND calibration_version = $3
               AND match_settings_version = $4 AND application_id = ANY($5)",
        ))
        .bind(input.organization_id)
        .bind(input.job_id)
        .bind(input.calibration_version)
        .bind(input.match_settings_version)
        .bind(&ids)
        .fetch_all(tx.conn())
        .await?
        .iter()
        .map(|row| {
            Ok((
                (row.try_get("application_id")?, row.try_get("evidence_key")?),
                row.try_get("attempts")?,
            ))
        })
        .collect::<Result<_, sqlx::Error>>()?;
        snapshot.outstanding += i64::try_from(found.len()).unwrap_or(PAGE);
        snapshot.exhausted &= found.iter().all(|one| {
            attempts
                .get(&(one.application, one.evidence.to_vec()))
                .is_some_and(|&spent| spent >= ATTEMPTS)
        });
        snapshot.running |= !live(&mut tx, EVALUATE_FIT_QUEUE, input.organization_id, &ids)
            .await?
            .is_empty();
    }
}

/// Publishes the snapshot, unless the job, a version or the evidence moved since the pass began.
async fn settle(jobs: &FitJobs, input: &RescoreJobInput, revision: i32) -> Result<(), Retry> {
    let snapshot = cohort(jobs, input).await?;
    let mut tx = begin(jobs, input).await?;
    let run = lock_run(&mut tx, input).await?;
    if !run.is_some_and(|run| run.revision == revision && run.pending == Some(revision)) {
        return Ok(());
    }
    let gave_up = snapshot.outstanding > 0 && snapshot.exhausted && !snapshot.running;
    on_run(&tenant_sql(SETTLE), input)
        .bind(snapshot.outstanding)
        .bind(jobs.clock.now().as_microsecond() as f64)
        .bind(gave_up)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    if gave_up {
        tracing::warn!(
            job_id = %input.job_id,
            calibration_version = input.calibration_version,
            match_settings_version = input.match_settings_version,
            outstanding = snapshot.outstanding,
            reason = "attempts_exhausted",
            "a re-score run ended incomplete"
        );
    }
    Ok(())
}
