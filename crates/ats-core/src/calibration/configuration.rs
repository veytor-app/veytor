//! Scores after a change of the embedding configuration (ADR 0016 A4). Reads report `pending` on
//! a digest mismatch at once; this asks for the evaluations.

use std::collections::BTreeMap;

use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::ai::EmbeddingSupport;
use crate::db::DbError;
use crate::fit::job::{FitJobs, Retry};
use crate::fit::read;
use crate::ids::{BusinessUnitId, OrganizationId};
use crate::queue::{EvaluateFitInput, RescoreOrganizationInput, ResumeQueue};
use crate::repo::tenant_sql;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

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

/// The sweep's half of A4: one task per organization that stores a score, so a changed
/// deployment default, which writes nothing, is found too.
pub async fn reconcile_embedding_digests(
    pool: &PgPool,
    queue: &dyn ResumeQueue,
) -> Result<(), DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let organizations: Vec<Uuid> =
        sqlx::query_scalar("SELECT DISTINCT organization_id FROM application_fit_evaluations")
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
/// without a current evaluation. From the sweep it asks only for a stored evaluation of another
/// configuration, so a failing application is not sent to the provider at every sweep. It stops
/// when a newer configuration takes effect.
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
            for subject in subjects {
                let Some(job) = facts.get(&subject.job) else {
                    continue;
                };
                let stored = evaluations.get(&subject.application);
                let asks = match stored {
                    Some(stored) if stored.is_current(&subject, job, &support) => false,
                    Some(stored) if !input.changed => stored.dimensions.is_none_or(|dimensions| {
                        configuration.digest(dimensions) != stored.config_digest
                    }),
                    _ => input.changed,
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
