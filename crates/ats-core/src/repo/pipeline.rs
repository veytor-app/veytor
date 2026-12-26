//! Pipeline storage scoped to a tenant and business unit.

use jiff::Timestamp;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId};
use crate::jobs::JobStatus;
use crate::repo::{job_gate, micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

#[derive(sqlx::FromRow, serde::Deserialize)]
pub struct Stage {
    pub id: Uuid,
    pub job_id: Uuid,
    pub category: String,
    pub default_key: Option<String>,
    pub name: Option<String>,
    pub position: String,
    pub entry_automations_json: sqlx::types::Json<Vec<crate::pipeline::stages::Automation>>,
    #[serde(default)]
    pub has_scorecard_template: bool,
    pub archived_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

macro_rules! stage_columns {
    () => {
        "id, job_id, category, default_key, name, position, entry_automations_json,
         EXISTS (SELECT 1 FROM scorecard_templates template
             WHERE template.organization_id = pipeline_stages.organization_id
               AND template.business_unit_id = pipeline_stages.business_unit_id
               AND template.job_id = pipeline_stages.job_id
               AND template.stage_id = pipeline_stages.id) AS has_scorecard_template,
         (extract(epoch FROM archived_at) * 1000000)::bigint AS archived_at,
         (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
         (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at"
    };
}

const LIST_STAGES: &str = concat!(
    "SELECT ",
    stage_columns!(),
    "
     FROM pipeline_stages
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
       AND ($4 OR archived_at IS NULL)
     ORDER BY position, id"
);
const JOB_FOR_STAGE_WRITE: &str = "
SELECT status FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR NO KEY UPDATE";
const GET_STAGE: &str = concat!(
    "SELECT ",
    stage_columns!(),
    "
     FROM pipeline_stages
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND id = $4"
);
const STAGE_FOR_UPDATE: &str = concat!(
    "SELECT ",
    stage_columns!(),
    "
     FROM pipeline_stages
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND id = $4
     FOR UPDATE"
);
const INSERT_STAGE: &str = concat!(
    "INSERT INTO pipeline_stages
         (id, organization_id, business_unit_id, job_id, category, name, position, created_at, updated_at)
     VALUES ($4, $1, $2, $3, 'active', $5, $6, to_timestamp($7::float8 / 1000000),
             to_timestamp($7::float8 / 1000000))
     RETURNING ", stage_columns!()
);
const UPDATE_STAGE: &str = concat!(
    "UPDATE pipeline_stages
     SET name = $5, position = $6, entry_automations_json = $7,
         updated_at = to_timestamp($8::float8 / 1000000)
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND id = $4
     RETURNING ",
    stage_columns!()
);
const ARCHIVE_STAGE: &str = concat!(
    "UPDATE pipeline_stages
     SET archived_at = to_timestamp($5::float8 / 1000000), updated_at = to_timestamp($5::float8 / 1000000)
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND id = $4
     RETURNING ", stage_columns!()
);
pub(super) const STAGE_HAS_APPLICATIONS: &str = "
SELECT EXISTS (
    SELECT 1 FROM (
        SELECT id FROM applications
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
          AND current_stage_id = $4
        ORDER BY stage_entered_at, id LIMIT 1
    ) AS first_application
)";
const REBALANCE: &str = "
UPDATE pipeline_stages AS stage
SET position = keys.position, updated_at = to_timestamp($6::float8 / 1000000)
FROM unnest($4::uuid[], $5::text[]) AS keys(id, position)
WHERE /*tenant*/stage.organization_id = $1 AND stage.business_unit_id = $2 AND stage.job_id = $3
  AND stage.id = keys.id AND stage.category = 'active' AND stage.archived_at IS NULL";

pub async fn list_stages(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    include_archived: bool,
) -> Result<Vec<Stage>, DbError> {
    Ok(sqlx::query_as(&tenant_sql(LIST_STAGES))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(include_archived)
        .fetch_all(tx.conn())
        .await?)
}

/// Holds the lock that serializes stage writes for this job until the transaction ends.
pub(crate) async fn lock_job_for_stage_write(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Option<JobStatus>, DbError> {
    job_gate::lock(tx.conn(), job).await?;
    let status: Option<String> = sqlx::query_scalar(&tenant_sql(JOB_FOR_STAGE_WRITE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    status
        .map(|status| {
            JobStatus::parse(&status)
                .ok_or_else(|| DbError::Query("invalid stored job status".into()))
        })
        .transpose()
}

pub(crate) async fn stage_in_unit(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    stage: Uuid,
) -> Result<bool, DbError> {
    const SQL: &str = "
        SELECT EXISTS (SELECT 1 FROM pipeline_stages
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3)";
    Ok(sqlx::query_scalar(&tenant_sql(SQL))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(stage)
        .fetch_one(tx.conn())
        .await?)
}

pub(crate) async fn get_stage(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stage: Uuid,
) -> Result<Option<Stage>, DbError> {
    Ok(sqlx::query_as(&tenant_sql(GET_STAGE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage)
        .fetch_optional(tx.conn())
        .await?)
}

pub(crate) async fn lock_stage_for_update(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stage: Uuid,
) -> Result<Option<Stage>, DbError> {
    Ok(sqlx::query_as(&tenant_sql(STAGE_FOR_UPDATE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage)
        .fetch_optional(tx.conn())
        .await?)
}

pub(crate) async fn insert_stage(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    id: Uuid,
    name: &str,
    position: &str,
    now: Timestamp,
) -> Result<Stage, DbError> {
    record_query(INSERT_STAGE);
    Ok(sqlx::query_as(INSERT_STAGE)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(id)
        .bind(name)
        .bind(position)
        .bind(micros(now))
        .fetch_one(tx.conn())
        .await?)
}

pub(crate) async fn update_stage(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stage: &Stage,
    now: Timestamp,
) -> Result<Stage, DbError> {
    Ok(sqlx::query_as(&tenant_sql(UPDATE_STAGE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage.id)
        .bind(&stage.name)
        .bind(&stage.position)
        .bind(&stage.entry_automations_json)
        .bind(micros(now))
        .fetch_one(tx.conn())
        .await?)
}

pub(crate) async fn archive_stage(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stage: Uuid,
    now: Timestamp,
) -> Result<Stage, DbError> {
    Ok(sqlx::query_as(&tenant_sql(ARCHIVE_STAGE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage)
        .bind(micros(now))
        .fetch_one(tx.conn())
        .await?)
}

pub(crate) async fn stage_has_applications(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stage: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(STAGE_HAS_APPLICATIONS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage)
        .fetch_one(tx.conn())
        .await?)
}

pub(crate) async fn rebalance(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    ids: &[Uuid],
    positions: &[String],
    now: Timestamp,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(REBALANCE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(ids)
        .bind(positions)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}
