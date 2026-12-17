//! PostgreSQL fixtures for tests that need a job, stages, and an application.

use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use crate::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use crate::testing::tenant_tx;

pub async fn insert_job(pool: &PgPool, org: OrganizationId, unit: BusinessUnitId) -> Uuid {
    let mut tx = tenant_tx(pool, org).await;
    let id = sqlx::query_scalar(
        "INSERT INTO jobs (id, organization_id, business_unit_id, title,
                           location_country_code, currency, created_by, created_at, updated_at)
         VALUES (gen_random_uuid(), $1, $2, 'Example job', 'US', 'USD',
                 jsonb_build_object('kind', 'user', 'id', $3::uuid),
                 TIMESTAMPTZ '2026-01-01 00:00:00+00', TIMESTAMPTZ '2026-01-01 00:00:00+00')
         RETURNING id",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(Uuid::nil())
    .fetch_one(tx.conn())
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

/// A staff application with its initial transition and two stages for move or scorecard tests.
#[derive(Debug, Clone)]
pub struct PipelineApplicationFixture {
    pub job_id: Uuid,
    pub candidate_id: CandidateId,
    pub applied_stage_id: Uuid,
    pub interview_stage_id: Uuid,
    pub application_id: Uuid,
    pub transition_id: Uuid,
}

pub async fn insert_application(
    pool: &PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate_id: CandidateId,
    actor: UserId,
    at: Timestamp,
) -> PipelineApplicationFixture {
    let job_id = insert_job(pool, org, unit).await;
    let mut tx = tenant_tx(pool, org).await;
    let stages: Vec<(Uuid, String)> = sqlx::query_as(
        "INSERT INTO pipeline_stages
            (id, organization_id, business_unit_id, job_id, category, default_key, position,
             created_at, updated_at)
         SELECT gen_random_uuid(), $1, $2, $3, category, default_key, position, $4::text::timestamptz, $4::text::timestamptz
         FROM (VALUES
            ('active', 'applied', 'C'),
            ('active', 'screening', 'O'),
            ('active', 'interview', 'b'),
            ('active', 'offer', 'n'),
            ('hired', 'hired', 'x'),
            ('rejected', 'rejected', 'y')
         ) AS stages(category, default_key, position)
         RETURNING id, default_key",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(job_id)
    .bind(at.to_string())
    .fetch_all(tx.conn())
    .await
    .unwrap();
    let stage_id = |key| {
        stages
            .iter()
            .find(|(_, stage_key)| stage_key == key)
            .unwrap()
            .0
    };
    let applied_stage_id = stage_id("applied");
    let interview_stage_id = stage_id("interview");
    let application_id = sqlx::query_scalar(
        "INSERT INTO applications
            (id, organization_id, business_unit_id, job_id, candidate_id, current_stage_id,
             stage_entered_at, source, created_by, created_at, updated_at)
         VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6::text::timestamptz, 'staff',
                 jsonb_build_object('kind', 'user', 'id', $7::uuid), $6::text::timestamptz, $6::text::timestamptz)
         RETURNING id",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(job_id)
    .bind(candidate_id.as_uuid())
    .bind(applied_stage_id)
    .bind(at.to_string())
    .bind(actor.as_uuid())
    .fetch_one(tx.conn())
    .await
    .unwrap();
    let transition_id = sqlx::query_scalar(
        "INSERT INTO stage_transitions
            (id, organization_id, business_unit_id, job_id, application_id, to_stage_id,
             moved_by, moved_at)
         VALUES (gen_random_uuid(), $1, $2, $3, $4, $5,
                 jsonb_build_object('kind', 'user', 'id', $6::uuid), $7::text::timestamptz)
         RETURNING id",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(job_id)
    .bind(application_id)
    .bind(applied_stage_id)
    .bind(actor.as_uuid())
    .bind(at.to_string())
    .fetch_one(tx.conn())
    .await
    .unwrap();
    tx.commit().await.unwrap();
    PipelineApplicationFixture {
        job_id,
        candidate_id,
        applied_stage_id,
        interview_stage_id,
        application_id,
        transition_id,
    }
}
