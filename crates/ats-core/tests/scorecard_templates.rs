//! Scorecard template lifecycle against PostgreSQL.

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{JobId, PipelineStageId};
use ats_core::jobs::{self, JobStatus, drafts::AttributeInput};
use ats_core::scorecards::{ScorecardError, templates};
use ats_core::testing::{self, TestDatabase};
use uuid::Uuid;

#[tokio::test]
async fn templates_validate_attributes_and_preserve_identity_across_edits() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "scorecard-templates").await;
    let owner = testing::insert_user(&pool, org, "owner@example.test", OrgRole::Owner, None).await;
    let at = "2026-01-01T00:00:00Z".parse().unwrap();
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        owner,
        "Example",
        "candidate@example.test",
        at,
    )
    .await;
    let application =
        testing::pipeline::insert_application(&pool, org, unit, candidate, owner, at).await;
    let job = JobId::from_uuid(application.job_id);
    let stage = PipelineStageId::from_uuid(application.interview_stage_id);
    let attribute_id = Uuid::new_v4();
    let attribute = |name: &str, criterion_id| AttributeInput {
        id: Some(attribute_id),
        name: name.into(),
        description: String::new(),
        criterion_id,
    };
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert!(
        templates::get(&mut tx, unit, job, stage)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        templates::put(&mut tx, unit, job, stage, vec![], at).await,
        Err(ScorecardError::Invalid(_)),
    ));
    assert!(matches!(
        templates::put(
            &mut tx,
            unit,
            job,
            stage,
            vec![attribute("Communication", Some(Uuid::new_v4()))],
            at
        )
        .await,
        Err(ScorecardError::Invalid(_)),
    ));
    let first = templates::put(
        &mut tx,
        unit,
        job,
        stage,
        vec![attribute("  Communication  ", None)],
        at,
    )
    .await
    .unwrap();
    assert_eq!(first.attributes[0].name, "Communication");
    assert_eq!(first.attributes[0].id, attribute_id);
    tx.commit().await.unwrap();

    let mut tx = testing::tenant_tx(&pool, org).await;
    let second = templates::put(
        &mut tx,
        unit,
        job,
        stage,
        vec![attribute("Collaboration", None)],
        at,
    )
    .await
    .unwrap();
    assert_eq!(second.id, first.id);
    tx.commit().await.unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert_eq!(
        templates::get(&mut tx, unit, job, stage)
            .await
            .unwrap()
            .unwrap()
            .attributes[0]
            .name,
        "Collaboration"
    );
    tx.commit().await.unwrap();

    jobs::testing::set_job_status(&pool, job, JobStatus::Closed, at).await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert!(matches!(
        templates::put(
            &mut tx,
            unit,
            job,
            stage,
            vec![attribute("Forbidden edit", None)],
            at
        )
        .await,
        Err(ScorecardError::JobState(JobStatus::Closed)),
    ));
}
