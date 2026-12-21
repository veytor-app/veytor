//! Job-stage scorecard templates. Editing a template never changes stored submissions.

use jiff::Timestamp;
use sqlx::types::Json;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId, PipelineStageId, ScorecardTemplateId};
use crate::jobs::{
    JobStatus, ScorecardAttribute,
    drafts::{self, AttributeInput, JobIssue},
};
use crate::repo::{self, from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

use super::ScorecardError;

#[derive(serde::Serialize, utoipa::ToSchema)]
#[schema(as = StageScorecardTemplate)]
pub struct Template {
    #[schema(value_type = String, format = "uuid")]
    pub id: ScorecardTemplateId,
    #[schema(value_type = String, format = "uuid")]
    pub stage_id: PipelineStageId,
    pub attributes: Vec<ScorecardAttribute>,
    #[serde(serialize_with = "serialize_timestamp")]
    #[schema(value_type = String, format = "date-time")]
    pub created_at: Timestamp,
    #[serde(serialize_with = "serialize_timestamp")]
    #[schema(value_type = String, format = "date-time")]
    pub updated_at: Timestamp,
}

fn serialize_timestamp<S: serde::Serializer>(
    value: &Timestamp,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&value.to_string())
}

#[derive(sqlx::FromRow)]
struct TemplateRow {
    id: Uuid,
    stage_id: Uuid,
    attributes: Json<Vec<ScorecardAttribute>>,
    created_at: i64,
    updated_at: i64,
}

impl From<TemplateRow> for Template {
    fn from(row: TemplateRow) -> Self {
        Self {
            id: ScorecardTemplateId::from_uuid(row.id),
            stage_id: PipelineStageId::from_uuid(row.stage_id),
            attributes: row.attributes.0,
            created_at: from_micros(row.created_at),
            updated_at: from_micros(row.updated_at),
        }
    }
}

const GET: &str = "
SELECT id, stage_id, attributes,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at
FROM scorecard_templates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND stage_id = $4";

const UPSERT: &str = "
INSERT INTO scorecard_templates
    (id, organization_id, business_unit_id, job_id, stage_id, attributes, created_at, updated_at)
VALUES ($5, $1, $2, $3, $4, $6,
    to_timestamp($7::bigint / 1000000) + ($7 % 1000000) * interval '1 microsecond',
    to_timestamp($7::bigint / 1000000) + ($7 % 1000000) * interval '1 microsecond')
ON CONFLICT (stage_id) DO UPDATE SET attributes = excluded.attributes,
    updated_at = greatest(scorecard_templates.updated_at, excluded.updated_at)
WHERE /*tenant*/scorecard_templates.organization_id = $1
    AND scorecard_templates.business_unit_id = $2 AND scorecard_templates.job_id = $3
RETURNING id, stage_id, attributes,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at";

pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stage: PipelineStageId,
) -> Result<Option<Template>, DbError> {
    Ok(sqlx::query_as::<_, TemplateRow>(&tenant_sql(GET))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .map(Template::from))
}

pub(super) async fn for_job(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Vec<Template>, DbError> {
    const SQL: &str = "
        SELECT id, stage_id, attributes,
            (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
            (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at
        FROM scorecard_templates
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3";
    Ok(sqlx::query_as::<_, TemplateRow>(&tenant_sql(SQL))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .fetch_all(tx.conn())
        .await?
        .into_iter()
        .map(Template::from)
        .collect())
}

/// Edit the template under the job and stage locks, in a guarded transaction.
pub async fn put(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stage: PipelineStageId,
    attributes: Vec<AttributeInput>,
    at: Timestamp,
) -> Result<Template, ScorecardError> {
    let status = repo::pipeline::lock_job_for_stage_write(tx, unit, job)
        .await?
        .ok_or(ScorecardError::NotFound)?;
    if matches!(status, JobStatus::Closed | JobStatus::Filled) {
        return Err(ScorecardError::JobState(status));
    }
    repo::pipeline::lock_stage_for_update(tx, unit, job, stage.as_uuid())
        .await?
        .ok_or(ScorecardError::NotFound)?;
    let job_content = repo::jobs::get(tx, unit, job)
        .await?
        .ok_or(ScorecardError::NotFound)?
        .content;
    let criteria = job_content
        .requirements
        .criteria
        .iter()
        .map(|criterion| criterion.id)
        .collect();

    let mut issues = Vec::new();
    if attributes.is_empty() {
        issues.push(JobIssue {
            pointer: "/attributes".to_owned(),
            code: "scorecard.too_few",
            message: "A scorecard needs at least one attribute.",
        });
    }
    let validated = drafts::validate_attributes(attributes, &criteria, &mut issues);
    if !issues.is_empty() {
        for issue in &mut issues {
            if let Some(pointer) = issue.pointer.strip_prefix("/scorecard_template") {
                issue.pointer = pointer.to_owned();
            }
        }
        return Err(ScorecardError::Invalid(issues));
    }

    let row = sqlx::query_as::<_, TemplateRow>(&tenant_sql(UPSERT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage.as_uuid())
        .bind(ScorecardTemplateId::new().as_uuid())
        .bind(Json(validated.attributes))
        .bind(micros(at))
        .fetch_one(tx.conn())
        .await
        .map_err(DbError::from)?;
    use crate::pipeline::events::{self, EventKind, NewEvent};
    events::record(
        tx,
        unit,
        job,
        NewEvent::new(EventKind::StagesChanged).stages([stage.as_uuid()]),
    )
    .await?;
    Ok(row.into())
}
