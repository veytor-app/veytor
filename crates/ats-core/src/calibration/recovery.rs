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
use crate::ai::{Clock, EmbeddingSupport};
use crate::db::DbError;
use crate::fit::job::{FitJobs, Retry};
use crate::fit::read;
use crate::ids::{BusinessUnitId, JobId, OrganizationId};
use crate::queue::{
    EVALUATE_FIT_QUEUE, EvaluateFitInput, RESCORE_APPLICATION_QUEUE, RescoreJobInput, ResumeQueue,
};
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
  completed_at IS NOT NULL AS fanned_out, incomplete_at IS NOT NULL AS ended,
  (extract(epoch FROM last_recovery_started_at) * 1000000)::bigint AS started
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

/// The re-score children that cover an application of the run (ADR 0011 section 5). One that
/// never started reads the settings of now, whatever save queued it. A started one counts only
/// under the key of this run.
///
/// Each key of a started child is one probe of the unique index of the live keys, which holds one
/// row for it. The range and the order are what make stale statistics harmless: with an equality,
/// PostgreSQL may walk the live tasks of the queue instead, once for the whole page.
const LIVE_RESCORES: &str = "\
SELECT split_part(concurrency_key, ':', 1) FROM underway.task
WHERE (CASE WHEN state = 'pending' AND last_attempt_at IS NULL
         THEN task_queue_name || ':' || split_part(concurrency_key, ':', 1) END)
  = ANY(ARRAY(SELECT $1 || ':' || application FROM unnest($2::uuid[]) AS application))
UNION ALL
SELECT started.application FROM unnest($3::text[]) AS wanted(key)
CROSS JOIN LATERAL (
  SELECT split_part(concurrency_key, ':', 1) AS application FROM underway.task
  WHERE task_queue_name = $1 AND state IN ('pending', 'in_progress')
    AND concurrency_key >= wanted.key AND concurrency_key <= wanted.key
  ORDER BY concurrency_key LIMIT 1) AS started";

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
    /// When the latest pass started, in microseconds.
    started: Option<i64>,
}

/// One pass: the evidence it is pinned to and when it started. A later pass of the same evidence
/// supersedes a pass whose worker stalled.
#[derive(Clone, Copy)]
struct Pass {
    revision: i32,
    started: i64,
}

impl Run {
    /// Whether `pass` is still the pass of this run.
    fn holds(&self, pass: Pass) -> bool {
        self.revision == pass.revision
            && self.pending == Some(pass.revision)
            && self.started == Some(pass.started)
    }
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
        started: row.try_get("started")?,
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
  AND calibration_version = $4 AND match_settings_version = $5
RETURNING (extract(epoch FROM last_recovery_started_at) * 1000000)::bigint";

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

async fn embedding_support(tx: &mut TenantTx, jobs: &FitJobs) -> Result<EmbeddingSupport, Retry> {
    jobs.gateway
        .embedding_support(tx, false)
        .await
        .map_err(|_| Retry)
}

/// The outstanding applications among `applications`: eligible for scoring, with no current
/// evaluation. Both rules are those of every read.
async fn outstanding(
    tx: &mut TenantTx,
    jobs: &FitJobs,
    input: &RescoreJobInput,
    support: &EmbeddingSupport,
    applications: &[Uuid],
) -> Result<Vec<Outstanding>, Retry> {
    let unit = BusinessUnitId::from_uuid(input.business_unit_id);
    let Some(job) = read::jobs(tx, unit, &[input.job_id])
        .await?
        .remove(&input.job_id)
    else {
        return Ok(Vec::new());
    };
    let subjects = read::subjects(tx, &jobs.keys, unit, applications, jobs.clock.now()).await?;
    let evaluations = read::evaluations(tx, unit, applications).await?;
    Ok(subjects
        .iter()
        .filter_map(|subject| {
            let (parse, grant) = subject.eligible()?;
            let current = evaluations
                .get(&subject.application)
                .is_some_and(|stored| stored.is_current(subject, &job, support));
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

/// The applications among `applications` that a queued or running task still covers: an
/// evaluation, or a re-score child.
async fn covered(
    tx: &mut TenantTx,
    input: &RescoreJobInput,
    applications: &[Uuid],
) -> Result<HashSet<Uuid>, DbError> {
    let mut covered = live(tx, EVALUATE_FIT_QUEUE, input.organization_id, applications).await?;
    let keys: Vec<String> = applications
        .iter()
        .map(|&application| child_key(application, input))
        .collect();
    let rescores: Vec<String> = sqlx::query_scalar(LIVE_RESCORES)
        .bind(RESCORE_APPLICATION_QUEUE)
        .bind(applications)
        .bind(&keys)
        .fetch_all(tx.conn())
        .await?;
    covered.extend(rescores.iter().filter_map(|id| id.parse::<Uuid>().ok()));
    Ok(covered)
}

/// `recover_calibration_rescore_run`: one pass. The queue runs it once; a failed pass is counted
/// here and only the sweep starts the next one.
pub async fn recover(jobs: &FitJobs, input: RescoreJobInput) -> Result<(), Retry> {
    let Some(started) = start_pass(jobs, &input).await? else {
        return Ok(());
    };
    let pass = async {
        enqueue_outstanding(jobs, &input, started).await?;
        settle(jobs, &input, started).await
    };
    let result = pass.await;
    if result.is_err() {
        fail_pass(jobs, &input, started).await?;
    }
    result
}

/// Records the start of a pass and returns what identifies it.
async fn start_pass(jobs: &FitJobs, input: &RescoreJobInput) -> Result<Option<Pass>, Retry> {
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
    let started: i64 = on_run(&tenant_sql(START_PASS), input)
        .bind(failed_passes)
        .bind(run.revision)
        .bind(now.as_microsecond() as f64)
        .fetch_one(tx.conn())
        .await?
        .try_get(0)?;
    tx.commit().await?;
    Ok(Some(Pass {
        revision: run.revision,
        started,
    }))
}

/// Charges one failed pass, unless newer evidence, a newer pass or a newer run superseded it.
async fn fail_pass(jobs: &FitJobs, input: &RescoreJobInput, pass: Pass) -> Result<(), Retry> {
    let mut tx = begin(jobs, input).await?;
    let run = lock_run(&mut tx, input).await?;
    if run.is_some_and(|run| run.holds(pass)) {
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
    pass: Pass,
) -> Result<(), Retry> {
    let mut after = Uuid::nil();
    loop {
        let mut read = begin(jobs, input).await?;
        let page = page_of_job(&mut read, input, after).await?;
        let Some(&last) = page.last() else {
            return Ok(());
        };
        after = last;
        let support = embedding_support(&mut read, jobs).await?;
        let found = outstanding(&mut read, jobs, input, &support, &page).await?;
        drop(read);
        if !found.is_empty() && !charge_page(jobs, input, pass, &found).await? {
            return Ok(());
        }
    }
}

/// Enqueues and charges one page in one transaction. `false` when the pass is superseded.
async fn charge_page(
    jobs: &FitJobs,
    input: &RescoreJobInput,
    pass: Pass,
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
    if !run.is_some_and(|run| run.holds(pass)) {
        return Ok(false);
    }
    let discovered: Vec<Uuid> = found.iter().map(|one| one.application).collect();
    let support = embedding_support(&mut tx, jobs).await?;
    let still = outstanding(&mut tx, jobs, input, &support, &discovered).await?;
    let running = covered(&mut tx, input, &discovered).await?;
    let mut eligible: Vec<&Outstanding> = still
        .iter()
        .filter(|one| locked.contains(&one.candidate))
        .collect();
    // Under a key that cannot be read an evaluation ends without a call (§6.7).
    let unreadable = if let EmbeddingSupport::Unusable(configuration) = &support {
        let ids: Vec<Uuid> = eligible.iter().map(|one| one.application).collect();
        let unit = BusinessUnitId::from_uuid(input.business_unit_id);
        let scorable = jobs
            .scores_from_vectors(&mut tx, unit, input.job_id, &ids, configuration)
            .await?;
        eligible.retain(|one| scorable.contains(&one.application));
        true
    } else {
        false
    };
    // Every pass takes the attempt rows in this order.
    eligible.sort_unstable_by_key(|one| one.application);
    let chargeable = lock_attempts(&mut tx, input, &eligible).await?;
    let tasks: Vec<(EvaluateFitInput, String)> = eligible
        .iter()
        .filter(|one| chargeable.contains(&one.application) && !running.contains(&one.application))
        .map(|one| {
            let task = EvaluateFitInput {
                organization_id: input.organization_id,
                business_unit_id: input.business_unit_id,
                application_id: one.application,
                in_bulk: true,
            };
            (task, child_key(one.application, input))
        })
        .collect();
    let enqueued: HashSet<Uuid> = if tasks.is_empty() {
        HashSet::new()
    } else if unreadable {
        // Only a re-score scores from stored vectors. No task of its key is live: `running`
        // holds those.
        jobs.queue.rescore_applications(tx.conn(), &tasks).await?;
        tasks.iter().map(|(task, _)| task.application_id).collect()
    } else {
        jobs.queue
            .evaluate_fits_if_absent(tx.conn(), &tasks)
            .await?
            .into_iter()
            .collect()
    };
    let charged: Vec<&Outstanding> = eligible
        .into_iter()
        .filter(|one| enqueued.contains(&one.application))
        .collect();
    charge(&mut tx, input, &charged).await?;
    tx.commit().await?;
    Ok(true)
}

/// The applications and the evidence of `rows`, position by position.
fn columns<'a>(rows: &[&'a Outstanding]) -> (Vec<Uuid>, Vec<&'a [u8]>) {
    rows.iter()
        .map(|one| (one.application, &one.evidence[..]))
        .unzip()
}

/// Writes the attempt row of each of `rows` that has none, locks all of them in the order of
/// `rows`, and returns the applications that have an attempt left.
async fn lock_attempts(
    tx: &mut TenantTx,
    input: &RescoreJobInput,
    rows: &[&Outstanding],
) -> Result<HashSet<Uuid>, DbError> {
    let (applications, evidence) = columns(rows);
    sqlx::query(
        "INSERT INTO job_rescore_recovery_attempts (organization_id, business_unit_id,
             job_id, calibration_version, match_settings_version, application_id,
             evidence_key)
         SELECT $1, $2, $3, $4, $5, wanted.application, wanted.evidence
         FROM unnest($6::uuid[], $7::bytea[]) AS wanted(application, evidence)
         ORDER BY wanted.application
         ON CONFLICT DO NOTHING",
    )
    .bind(input.organization_id)
    .bind(input.business_unit_id)
    .bind(input.job_id)
    .bind(input.calibration_version)
    .bind(input.match_settings_version)
    .bind(&applications)
    .bind(&evidence)
    .execute(tx.conn())
    .await?;
    let attempts: Vec<(Uuid, i16)> = sqlx::query_as(&tenant_sql(
        "SELECT application_id, attempts FROM job_rescore_recovery_attempts
         WHERE /*tenant*/organization_id = $1 AND job_id = $2 AND calibration_version = $3
           AND match_settings_version = $4
           AND (application_id, evidence_key) IN
             (SELECT * FROM unnest($5::uuid[], $6::bytea[]))
         ORDER BY application_id, evidence_key
         FOR UPDATE",
    ))
    .bind(input.organization_id)
    .bind(input.job_id)
    .bind(input.calibration_version)
    .bind(input.match_settings_version)
    .bind(&applications)
    .bind(&evidence)
    .fetch_all(tx.conn())
    .await?;
    Ok(attempts
        .into_iter()
        .filter(|&(_, spent)| spent < ATTEMPTS)
        .map(|(application, _)| application)
        .collect())
}

/// Charges one attempt to each of `rows`, which [`lock_attempts`] locked.
async fn charge(
    tx: &mut TenantTx,
    input: &RescoreJobInput,
    rows: &[&Outstanding],
) -> Result<(), DbError> {
    let (applications, evidence) = columns(rows);
    sqlx::query(&tenant_sql(
        "UPDATE job_rescore_recovery_attempts SET attempts = attempts + 1
         WHERE /*tenant*/organization_id = $1 AND job_id = $2 AND calibration_version = $3
           AND match_settings_version = $4
           AND (application_id, evidence_key) IN
             (SELECT * FROM unnest($5::uuid[], $6::bytea[]))",
    ))
    .bind(input.organization_id)
    .bind(input.job_id)
    .bind(input.calibration_version)
    .bind(input.match_settings_version)
    .bind(&applications)
    .bind(&evidence)
    .execute(tx.conn())
    .await?;
    Ok(())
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
        let support = embedding_support(&mut tx, jobs).await?;
        let found = outstanding(&mut tx, jobs, input, &support, &page).await?;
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
        snapshot.running |= !covered(&mut tx, input, &ids).await?.is_empty();
    }
}

/// Publishes the snapshot, unless the job, a version or the evidence moved since the pass began,
/// or a newer pass started.
async fn settle(jobs: &FitJobs, input: &RescoreJobInput, pass: Pass) -> Result<(), Retry> {
    let snapshot = cohort(jobs, input).await?;
    let mut tx = begin(jobs, input).await?;
    let run = lock_run(&mut tx, input).await?;
    if !run.is_some_and(|run| run.holds(pass)) {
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

#[cfg(test)]
mod tests {
    use sqlx::{PgPool, Row};
    use uuid::Uuid;

    use super::LIVE_RESCORES;
    use crate::db;
    use crate::testing::TestDatabase;

    const QUEUE: &str = "fit.rescore_application";

    /// Rows and index entries of `underway.task` that the current transaction has read.
    const READ: &str = "SELECT sum(pg_stat_get_xact_tuples_returned(r))::bigint FROM (
        SELECT 'underway.task'::regclass::oid
        UNION ALL
        SELECT indexrelid FROM pg_index WHERE indrelid = 'underway.task'::regclass
    ) AS relations(r)";

    /// What the statistics of `underway.task` were taken from.
    #[derive(Clone, Copy, Debug)]
    enum Statistics {
        NeverTaken,
        EmptyTable,
        Fresh,
        /// Waiting tasks of another queue and none of this one.
        OtherQueueOnly,
    }

    /// Seeds one child per application: never started, or `started` once and waiting for a retry.
    async fn seed_children(pool: &PgPool, applications: &[Uuid], started: bool) {
        sqlx::query(
            "INSERT INTO underway.task (id, task_queue_name, input, concurrency_key,
                 last_attempt_at)
             SELECT gen_random_uuid(), $1, '{}', a::text || ':1:0', CASE WHEN $3 THEN now() END
             FROM unnest($2::uuid[]) AS a",
        )
        .bind(QUEUE)
        .bind(applications)
        .bind(started)
        .execute(pool)
        .await
        .expect("waiting tasks");
    }

    async fn analyze(pool: &PgPool) {
        sqlx::query("ANALYZE underway.task")
            .execute(pool)
            .await
            .expect("statistics");
    }

    const PAGE: usize = 500;

    /// The sizes of the queue and what its statistics were taken from.
    const CASES: [(Statistics, usize); 5] = [
        (Statistics::EmptyTable, 20_000),
        (Statistics::Fresh, 20_000),
        (Statistics::NeverTaken, 2_500),
        (Statistics::OtherQueueOnly, 2_500),
        (Statistics::OtherQueueOnly, 20_000),
    ];

    /// A queue of `waiting` children, and a page of applications of which every other one has
    /// a child there.
    async fn queue_and_page(
        statistics: Statistics,
        waiting: usize,
        started: bool,
    ) -> (TestDatabase, PgPool, Vec<Uuid>) {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.expect("a pool");
        db::migrate(&pool).await.expect("the schema");
        sqlx::raw_sql(
            "ALTER TABLE underway.task SET (autovacuum_enabled = false);
             INSERT INTO underway.task_queue (name)
             VALUES ('fit.rescore_application'), ('other');",
        )
        .execute(&pool)
        .await
        .expect("the queues");
        let queued: Vec<Uuid> = (0..waiting).map(|_| Uuid::new_v4()).collect();
        match statistics {
            Statistics::NeverTaken => seed_children(&pool, &queued, started).await,
            Statistics::EmptyTable => {
                analyze(&pool).await;
                seed_children(&pool, &queued, started).await;
            }
            Statistics::Fresh => {
                seed_children(&pool, &queued, started).await;
                analyze(&pool).await;
            }
            Statistics::OtherQueueOnly => {
                // Without a key, as most queues write their tasks.
                sqlx::query(
                    "INSERT INTO underway.task (id, task_queue_name, input)
                     SELECT gen_random_uuid(), 'other', '{}' FROM generate_series(1, 30)",
                )
                .execute(&pool)
                .await
                .expect("another queue");
                analyze(&pool).await;
                seed_children(&pool, &queued, started).await;
            }
        }
        let page = (0..PAGE)
            .map(|n| {
                if n % 2 == 0 {
                    queued[n]
                } else {
                    Uuid::new_v4()
                }
            })
            .collect();
        (database, pool, page)
    }

    #[tokio::test]
    async fn the_waiting_rescore_children_are_found_without_reading_the_queue() {
        for (statistics, waiting) in CASES {
            let (_database, pool, page) = queue_and_page(statistics, waiting, false).await;
            // The lookup of the waiting children. The one of the started children, after it,
            // has its own index.
            let (waiting_children, _) = LIVE_RESCORES.split_once("UNION ALL").expect("two parts");

            let mut tx = pool.begin().await.expect("a transaction");
            let found = sqlx::query(waiting_children)
                .bind(QUEUE)
                .bind(&page)
                .fetch_all(&mut *tx)
                .await
                .expect("the lookup");
            let read: i64 = sqlx::query_scalar(READ)
                .fetch_one(&mut *tx)
                .await
                .expect("the reads");

            let state = format!("{statistics:?} statistics, {waiting} waiting");
            assert_eq!(found.len(), PAGE / 2, "{state}");
            assert!(
                found
                    .iter()
                    .all(|row| page.contains(&row.get::<String, _>(0).parse().expect("an id"))),
                "{state}"
            );
            assert!(
                read <= PAGE as i64,
                "{state}: {read} rows and index entries read for {PAGE} applications"
            );
        }
    }

    /// A pass looks up page after page on one connection, so PostgreSQL may keep one plan for
    /// the statement after five runs.
    #[tokio::test]
    async fn the_started_rescore_children_are_found_without_reading_the_queue() {
        for (statistics, waiting) in CASES {
            let (_database, pool, page) = queue_and_page(statistics, waiting, true).await;
            let keys: Vec<String> = page.iter().map(|one| format!("{one}:1:0")).collect();

            let mut tx = pool.begin().await.expect("a transaction");
            let mut before = 0;
            for run in 1..=8 {
                let found = sqlx::query(LIVE_RESCORES)
                    .bind(QUEUE)
                    .bind(&page)
                    .bind(&keys)
                    .fetch_all(&mut *tx)
                    .await
                    .expect("the lookup");
                let total: i64 = sqlx::query_scalar(READ)
                    .fetch_one(&mut *tx)
                    .await
                    .expect("the reads");
                let read = total - before;
                before = total;

                let state = format!("{statistics:?} statistics, {waiting} started, run {run}");
                assert_eq!(found.len(), PAGE / 2, "{state}");
                assert!(
                    read <= PAGE as i64,
                    "{state}: {read} rows and index entries read for {PAGE} applications"
                );
            }
        }
    }
}
