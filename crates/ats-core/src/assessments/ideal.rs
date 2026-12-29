//! A job's ideal DISC profile (spec §5.3, §7.2). It is not job content: it changes in every
//! status but `closed` and `filled`, sends nothing back to approval, and no public read selects
//! it.

use std::collections::BTreeMap;

use sqlx::types::Json;
use uuid::Uuid;

use super::disc::DiscVector;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId};
use crate::repo::tenant_sql;
use crate::tenancy::TenantTx;

const GET_MANY: &str = "\
SELECT id, ideal_disc_vector
FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)
  AND ideal_disc_vector IS NOT NULL";

const SET: &str = "\
UPDATE jobs
SET ideal_disc_vector = $4
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

/// The ideal profiles of those of `jobs` that have one.
pub async fn of_jobs(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    jobs: &[JobId],
) -> Result<BTreeMap<JobId, DiscVector>, DbError> {
    let ids: Vec<Uuid> = jobs.iter().map(|job| job.as_uuid()).collect();
    let rows = sqlx::query_as::<_, (Uuid, Json<DiscVector>)>(&tenant_sql(GET_MANY))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(ids)
        .fetch_all(tx.conn())
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, vector)| (JobId::from_uuid(id), vector.0))
        .collect())
}

/// Sets or, with `None`, removes a job's ideal profile. The caller holds the job's row lock.
pub async fn set(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    profile: Option<DiscVector>,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(SET))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(profile.map(Json))
        .execute(tx.conn())
        .await?;
    Ok(())
}
