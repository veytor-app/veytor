//! `screening_question_sets` (spec §5.2): at most one set per job, read and changed through the
//! caller's own tenant transaction. Every query filters by the organization and the business unit
//! of the job.

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId, ScreeningQuestionSetId};
use crate::messaging::screening::ScreeningQuestion;
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

/// The screening questions of one job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredQuestionSet {
    pub id: ScreeningQuestionSetId,
    pub job_id: JobId,
    pub questions: Vec<ScreeningQuestion>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

const GET: &str = "\
SELECT id, job_id, questions::text AS questions,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at
FROM screening_question_sets
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3";

const UPSERT: &str = "\
INSERT INTO screening_question_sets AS s
    (id, organization_id, business_unit_id, job_id, questions, created_at, updated_at)
VALUES ($4, $1, $2, $3, $5::text::jsonb, to_timestamp($6::float8 / 1000000),
    to_timestamp($6::float8 / 1000000))
ON CONFLICT (job_id) DO UPDATE SET
    questions = EXCLUDED.questions,
    updated_at = EXCLUDED.updated_at
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2
RETURNING id, job_id, questions::text AS questions,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at";

/// Every query of this module that filters by the tenant, so a test can prove it ran each one
/// (REL-01). The upsert's conflict arm filters explicitly on both columns.
pub const QUERIES: [&str; 2] = [GET, UPSERT];

fn stored(row: &PgRow) -> Result<StoredQuestionSet, DbError> {
    let questions: String = row.try_get("questions")?;
    Ok(StoredQuestionSet {
        id: ScreeningQuestionSetId::from_uuid(row.try_get("id")?),
        job_id: JobId::from_uuid(row.try_get("job_id")?),
        questions: serde_json::from_str(&questions).map_err(|err| DbError::Query(Box::new(err)))?,
        created_at: from_micros(row.try_get("created_at")?),
        updated_at: from_micros(row.try_get("updated_at")?),
    })
}

/// The job's question set, or `None` (also for a job of another unit or organization).
pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Option<StoredQuestionSet>, DbError> {
    let row = sqlx::query(&tenant_sql(GET))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(stored).transpose()
}

/// Stores the job's question set, replacing the previous one. The caller holds the job's row
/// lock and has checked its status. `None` when the set belongs to another unit of the
/// organization (the composite key makes that impossible for a real job).
pub async fn save(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    questions: &[ScreeningQuestion],
    now: Timestamp,
) -> Result<Option<StoredQuestionSet>, DbError> {
    let json = serde_json::to_string(questions).map_err(|err| DbError::Query(Box::new(err)))?;
    let row = sqlx::query(&tenant_sql(UPSERT))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(ScreeningQuestionSetId::new().as_uuid())
        .bind(json)
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(stored).transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_filtered_query_names_the_tenant_filter() {
        for query in QUERIES {
            assert!(query.contains("/*tenant*/"), "{query}");
        }
    }
}
