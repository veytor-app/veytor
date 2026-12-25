//! The organization's scan for missing scores (resume matching spec §7.6): after a change of the
//! embedding configuration (ADR 0016 A4), and hourly for what no other job asks for again.
//! Reads report these as `pending` at once; this asks for the evaluations.

use std::collections::{BTreeMap, HashSet};

use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::recovery::live;
use crate::ai::EmbeddingSupport;
use crate::db::DbError;
use crate::fit::job::{FitJobs, Retry};
use crate::fit::read::{self, Standing};
use crate::ids::{BusinessUnitId, OrganizationId};
use crate::queue::{EvaluateFitInput, RescoreOrganizationInput, ResumeQueue};
use crate::repo::tenant_sql;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// The jobs of `$2` with a re-score run of their current settings. The run recovery owns their
/// missing scores.
const CURRENT_RUNS: &str = "\
SELECT r.job_id FROM job_rescore_runs r
JOIN jobs j ON j.organization_id = r.organization_id
  AND j.business_unit_id = r.business_unit_id AND j.id = r.job_id
  AND j.match_settings_version = r.match_settings_version
WHERE /*tenant*/r.organization_id = $1 AND r.job_id = ANY($2) AND r.calibration_version = 0";

/// The applications of one batch.
const BATCH: i64 = 500;

/// The applications of open jobs, after `$2`.
const OPEN_APPLICATIONS: &str = "\
SELECT a.id, a.business_unit_id, a.job_id FROM applications a
JOIN jobs j ON j.organization_id = a.organization_id
  AND j.business_unit_id = a.business_unit_id AND j.id = a.job_id
WHERE /*tenant*/a.organization_id = $1 AND a.id > $2 AND j.status = 'open'
ORDER BY a.id LIMIT $3";

/// Asks, in the transaction that stored another embedding configuration, for the organization's
/// one scan.
pub async fn request_rescore(queue: &dyn ResumeQueue, tx: &mut TenantTx) -> Result<(), DbError> {
    let input = RescoreOrganizationInput {
        organization_id: tx.organization_id().as_uuid(),
        changed: true,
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
            changed: false,
        };
        queue
            .rescore_organization(tx.conn(), &input, Some(&organization_id.to_string()))
            .await?;
    }
    tx.commit().await
}

/// The one task of an organization. After a stored change it asks for every eligible application
/// without a current evaluation. From the sweep it asks for one that is `pending` with no task
/// under way, and in a job with a current run only for one of another configuration. A recorded
/// `evaluation_failed` is not `pending`: that call was paid. It stops when a newer configuration
/// takes effect.
pub async fn rescore_organization(
    jobs: &FitJobs,
    input: RescoreOrganizationInput,
) -> Result<(), Retry> {
    let organization = OrganizationId::from_uuid(input.organization_id);
    let mut target = None;
    let mut after = Uuid::nil();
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
        if target.get_or_insert_with(|| configuration.clone()) != configuration {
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
            let facts = read::jobs(&mut tx, unit, &job_ids).await?;
            let subjects = read::subjects(&mut tx, &jobs.keys, unit, &ids, now).await?;
            let evaluations = read::evaluations(&mut tx, unit, &ids).await?;
            let sweep = if input.changed {
                None
            } else {
                let standings =
                    read::standings(&mut tx, &jobs.keys, &support, unit, &ids, now).await?;
                let runs: HashSet<Uuid> = sqlx::query_scalar(&tenant_sql(CURRENT_RUNS))
                    .bind(input.organization_id)
                    .bind(&job_ids)
                    .fetch_all(tx.conn())
                    .await?
                    .into_iter()
                    .collect();
                let running = live(&mut tx, input.organization_id, &ids).await?;
                Some((standings, runs, running))
            };
            for subject in subjects {
                let Some(job) = facts.get(&subject.job) else {
                    continue;
                };
                let stored = evaluations.get(&subject.application);
                let asks = match &sweep {
                    None => !stored.is_some_and(|s| s.is_current(&subject, job, &support)),
                    Some((standings, runs, running)) => {
                        matches!(
                            standings.get(&subject.application),
                            Some(Standing::Pending(_))
                        ) && !running.contains(&subject.application)
                            && (!runs.contains(&subject.job)
                                || stored.is_some_and(|stored| {
                                    stored.dimensions.is_none_or(|dimensions| {
                                        configuration.digest(dimensions) != stored.config_digest
                                    })
                                }))
                    }
                };
                if !asks || subject.eligible().is_none() {
                    continue;
                }
                let evaluation = EvaluateFitInput {
                    organization_id: input.organization_id,
                    business_unit_id: unit_id,
                    application_id: subject.application,
                };
                let key = format!("{}:{}", subject.application, configuration.digest(0));
                jobs.queue
                    .evaluate_fit_if_absent(tx.conn(), &evaluation, &key)
                    .await?;
            }
        }
        tx.commit().await?;
    }
}
