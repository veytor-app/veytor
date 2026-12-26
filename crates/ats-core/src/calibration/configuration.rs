//! The organization's scan for missing scores (resume matching spec §7.6): after a change of the
//! embedding configuration (ADR 0016 A4), and hourly for what no other job asks for again.
//! Reads report these as `pending` at once; this asks for the evaluations, and hourly for the
//! missing explanations of current scores (§7.7).

use std::collections::{BTreeMap, HashSet};

use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::recovery::live;
use crate::ai::EmbeddingSupport;
use crate::db::DbError;
use crate::fit::claims;
use crate::fit::job::{FitJobs, Retry, request_explanation};
use crate::fit::read::{self, Standing};
use crate::ids::{BusinessUnitId, OrganizationId};
use crate::queue::{
    EVALUATE_FIT_QUEUE, EXPLAIN_FIT_QUEUE, EvaluateFitInput, RescoreOrganizationInput, ResumeQueue,
};
use crate::repo::tenant_sql;
use crate::talent::EmbeddingConfiguration;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// The jobs of `$2` with a re-score run of their current settings that has not ended
/// `incomplete`. The run recovery owns their missing scores.
const CURRENT_RUNS: &str = "\
SELECT r.job_id FROM job_rescore_runs r
JOIN jobs j ON j.organization_id = r.organization_id
  AND j.business_unit_id = r.business_unit_id AND j.id = r.job_id
  AND j.match_settings_version = r.match_settings_version
WHERE /*tenant*/r.organization_id = $1 AND r.job_id = ANY($2) AND r.calibration_version = 0
    AND r.incomplete_at IS NULL";

/// The applications of one batch.
const BATCH: i64 = 500;

/// The explanations one run of the sweep asks for at most, so a large job does not fill the
/// queue. The next run goes on with the rest.
const EXPLANATIONS: usize = 500;

/// The applications of open jobs, after `$2`.
const OPEN_APPLICATIONS: &str = "\
SELECT a.id, a.business_unit_id, a.job_id FROM applications a
JOIN jobs j ON j.organization_id = a.organization_id
  AND j.business_unit_id = a.business_unit_id AND j.id = a.job_id
WHERE /*tenant*/a.organization_id = $1 AND a.id > $2 AND j.status = 'open'
ORDER BY a.id LIMIT $3";

/// Asks, in the transaction that stored another embedding configuration, for the organization's
/// one scan.
pub async fn request_rescore(
    queue: &dyn ResumeQueue,
    tx: &mut TenantTx,
    stored: &EmbeddingConfiguration,
) -> Result<(), DbError> {
    let input = RescoreOrganizationInput {
        organization_id: tx.organization_id().as_uuid(),
        target: Some(stored.digest(0)),
    };
    queue.rescore_organization(tx.conn(), &input, None).await
}

/// The hourly sweep: one task per organization with an open job. It finds a changed deployment
/// default, which writes nothing, and an evaluation that gave up before anything was sent.
pub async fn reconcile_embedding_digests(
    pool: &PgPool,
    queue: &dyn ResumeQueue,
) -> Result<(), DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let organizations: Vec<Uuid> =
        sqlx::query_scalar("SELECT DISTINCT organization_id FROM jobs WHERE status = 'open'")
            .fetch_all(tx.conn())
            .await?;
    for organization_id in organizations {
        let input = RescoreOrganizationInput {
            organization_id,
            target: None,
        };
        queue
            .rescore_organization(tx.conn(), &input, Some(&organization_id.to_string()))
            .await?;
    }
    tx.commit().await
}

/// The one task of an organization. It asks for the eligible applications that are `pending`: a
/// recorded `evaluation_failed` is not, since that call was paid. The sweep also leaves out one
/// with a task under way, and in a job whose current run is still recovering takes only one of
/// another configuration. The task stops when the configuration is no longer the one it is for.
pub async fn rescore_organization(
    jobs: &FitJobs,
    input: RescoreOrganizationInput,
) -> Result<(), Retry> {
    let organization = OrganizationId::from_uuid(input.organization_id);
    let mut target = input.target.clone();
    let mut after = Uuid::nil();
    // Only the hourly sweep asks for explanations: a new score asks for its own.
    let mut explanations = if input.target.is_none() {
        EXPLANATIONS
    } else {
        0
    };
    loop {
        let mut tx = TenantTx::begin_guarded(
            &jobs.pool,
            &TenantScope::new(organization),
            jobs.lock_timeout,
        )
        .await?;
        let support = jobs
            .gateway
            .embedding_support(&mut tx, false)
            .await
            .map_err(|_| Retry)?;
        let EmbeddingSupport::Configured(configuration) = &support else {
            return Ok(());
        };
        let digest = configuration.digest(0);
        if *target.get_or_insert_with(|| digest.clone()) != digest {
            return Ok(());
        }
        let rows = sqlx::query(&tenant_sql(OPEN_APPLICATIONS))
            .bind(input.organization_id)
            .bind(after)
            .bind(BATCH)
            .fetch_all(tx.conn())
            .await?;
        if rows.is_empty() {
            return Ok(());
        }
        let mut units: BTreeMap<Uuid, Vec<(Uuid, Uuid)>> = BTreeMap::new();
        for row in &rows {
            let application: Uuid = row.try_get("id")?;
            after = application;
            units
                .entry(row.try_get("business_unit_id")?)
                .or_default()
                .push((application, row.try_get("job_id")?));
        }
        let now = jobs.clock.now();
        for (unit_id, applications) in units {
            let unit = BusinessUnitId::from_uuid(unit_id);
            let ids: Vec<Uuid> = applications.iter().map(|(id, _)| *id).collect();
            let job_ids: Vec<Uuid> = applications.iter().map(|(_, job)| *job).collect();
            let subjects = read::subjects(&mut tx, &jobs.keys, unit, &ids, now).await?;
            let evaluations = read::evaluations(&mut tx, unit, &ids).await?;
            let standings = read::standings(&mut tx, &jobs.keys, &support, unit, &ids, now).await?;
            let sweep = if input.target.is_some() {
                None
            } else {
                let runs: HashSet<Uuid> = sqlx::query_scalar(&tenant_sql(CURRENT_RUNS))
                    .bind(input.organization_id)
                    .bind(&job_ids)
                    .fetch_all(tx.conn())
                    .await?
                    .into_iter()
                    .collect();
                let running =
                    live(&mut tx, EVALUATE_FIT_QUEUE, input.organization_id, &ids).await?;
                Some((runs, running))
            };
            if explanations > 0 {
                // Read before what is stored: a task that has ended since has committed it.
                let explaining =
                    live(&mut tx, EXPLAIN_FIT_QUEUE, input.organization_id, &ids).await?;
                let scored: Vec<(Uuid, Uuid)> = subjects
                    .iter()
                    .filter(|subject| {
                        matches!(
                            standings.get(&subject.application),
                            Some(Standing::Scored { .. })
                        ) && !explaining.contains(&subject.application)
                    })
                    .map(|subject| (subject.application, subject.candidate))
                    .collect();
                let missing = read::unexplained(
                    &mut tx,
                    &jobs.keys,
                    &support,
                    unit,
                    &scored,
                    i64::try_from(explanations).unwrap_or(i64::MAX),
                    now,
                )
                .await?;
                for application in missing {
                    request_explanation(&*jobs.queue, &mut tx, unit, application).await?;
                    explanations -= 1;
                }
            }
            let facts = read::jobs(&mut tx, unit, &job_ids).await?;
            // A claim that waits, or is spent, lets no run call: leave those out.
            let closed = claims::closed_scores(&mut tx, &ids, now).await?;
            for subject in subjects {
                let pending = matches!(
                    standings.get(&subject.application),
                    Some(Standing::Pending(_))
                );
                let asks = pending
                    && sweep.as_ref().is_none_or(|(runs, running)| {
                        !running.contains(&subject.application)
                            && (!runs.contains(&subject.job)
                                || evaluations.get(&subject.application).is_some_and(|stored| {
                                    stored.dimensions.is_none_or(|dimensions| {
                                        configuration.digest(dimensions) != stored.config_digest
                                    })
                                }))
                    });
                let Some((parse, grant)) = subject.eligible().filter(|_| asks) else {
                    continue;
                };
                if facts.get(&subject.job).is_some_and(|job| {
                    let inputs = read::inputs_digest(parse, grant, job, &support);
                    closed.contains(&(subject.application, inputs))
                }) {
                    continue;
                }
                let evaluation = EvaluateFitInput {
                    organization_id: input.organization_id,
                    business_unit_id: unit_id,
                    application_id: subject.application,
                    in_bulk: true,
                };
                let key = format!("{}:{digest}", subject.application);
                jobs.queue
                    .evaluate_fit_if_absent(tx.conn(), &evaluation, &key)
                    .await?;
            }
        }
        tx.commit().await?;
    }
}
