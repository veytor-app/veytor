//! Scorecard storage constraints and tenant isolation against PostgreSQL.

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::testing::{self, TestDatabase};
use sqlx::Acquire as _;
use uuid::Uuid;

#[tokio::test]
async fn scorecard_rows_require_the_same_job_and_tenant_and_a_complete_submission() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();

    let (org, unit) = testing::create_organization(&pool, "scorecard-tenant").await;
    let (other_org, other_unit) = testing::create_organization(&pool, "scorecard-other").await;
    let user = testing::insert_user(&pool, org, "staff@example.test", OrgRole::Owner, None).await;
    let other_user =
        testing::insert_user(&pool, other_org, "staff@example.test", OrgRole::Owner, None).await;
    let at = "2026-01-01T00:00:00Z".parse().unwrap();
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        user,
        "Candidate",
        "candidate@example.test",
        at,
    )
    .await;
    let other_candidate = testing::insert_candidate(
        &pool,
        other_org,
        other_unit,
        other_user,
        "Other",
        "other@example.test",
        at,
    )
    .await;
    let first = testing::pipeline::insert_application(&pool, org, unit, candidate, user, at).await;
    let second = testing::pipeline::insert_application(&pool, org, unit, candidate, user, at).await;
    let other = testing::pipeline::insert_application(
        &pool,
        other_org,
        other_unit,
        other_candidate,
        other_user,
        at,
    )
    .await;

    let attributes = serde_json::json!([{
        "id": Uuid::new_v4(),
        "name": "Communication",
        "description": "",
        "criterion_id": null
    }]);
    let mut tx = pool.begin().await.unwrap();
    for (tenant, business_unit, application, interviewer) in [
        (org, unit, &first, user),
        (other_org, other_unit, &other, other_user),
    ] {
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(tenant.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO scorecard_templates
                (id, organization_id, business_unit_id, job_id, stage_id, attributes, created_at, updated_at)
             VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, now(), now())",
        )
        .bind(tenant.as_uuid())
        .bind(business_unit.as_uuid())
        .bind(application.job_id)
        .bind(application.interview_stage_id)
        .bind(&attributes)
        .execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO scorecard_submissions
                (id, organization_id, business_unit_id, job_id, application_id, stage_id,
                 interviewer_user_id, status, requested_by, requested_at)
             VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6, 'requested',
                     jsonb_build_object('kind', 'user', 'id', $6::uuid), now())",
        )
        .bind(tenant.as_uuid())
        .bind(business_unit.as_uuid())
        .bind(application.job_id)
        .bind(application.application_id)
        .bind(application.interview_stage_id)
        .bind(interviewer.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    for table in ["scorecard_templates", "scorecard_submissions"] {
        let forced: bool = sqlx::query_scalar(
            "SELECT relrowsecurity AND relforcerowsecurity FROM pg_class WHERE oid = $1::regclass",
        )
        .bind(table)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert!(forced, "{table}");
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(count, 0, "{table} without tenant scope");
    }
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    for table in ["scorecard_templates", "scorecard_submissions"] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(count, 1, "{table} with tenant scope");
    }

    for (statement, value, expected) in [
        (
            "UPDATE scorecard_templates SET stage_id = $1",
            second.interview_stage_id,
            "23503",
        ),
        (
            "UPDATE scorecard_submissions SET application_id = $1",
            second.application_id,
            "23503",
        ),
        (
            "UPDATE scorecard_submissions SET stage_id = $1",
            second.interview_stage_id,
            "23503",
        ),
        (
            "UPDATE scorecard_submissions SET interviewer_user_id = $1",
            other_user.as_uuid(),
            "23503",
        ),
        (
            "UPDATE scorecard_submissions SET organization_id = $1",
            other_org.as_uuid(),
            "42501",
        ),
    ] {
        let mut savepoint = tx.begin().await.unwrap();
        let error = sqlx::query(statement)
            .bind(value)
            .execute(&mut *savepoint)
            .await
            .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some(expected),
            "{statement}"
        );
        savepoint.rollback().await.unwrap();
    }

    for statement in [
        "UPDATE scorecard_submissions SET status = 'submitted'",
        "UPDATE scorecard_submissions SET submitted_at = now()",
        "UPDATE scorecard_templates SET attributes = '[]'",
    ] {
        let mut savepoint = tx.begin().await.unwrap();
        let error = sqlx::query(statement)
            .execute(&mut *savepoint)
            .await
            .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("23514"),
            "{statement}"
        );
        savepoint.rollback().await.unwrap();
    }
    for statement in [
        "INSERT INTO scorecard_templates (id, organization_id, business_unit_id, job_id, stage_id, attributes, created_at, updated_at)
         SELECT gen_random_uuid(), organization_id, business_unit_id, job_id, stage_id, attributes, now(), now()
         FROM scorecard_templates",
        "INSERT INTO scorecard_submissions (id, organization_id, business_unit_id, job_id, application_id, stage_id, interviewer_user_id, status, requested_by, requested_at)
         SELECT gen_random_uuid(), organization_id, business_unit_id, job_id, application_id, stage_id, interviewer_user_id, status, requested_by, now()
         FROM scorecard_submissions",
    ] {
        let mut savepoint = tx.begin().await.unwrap();
        let error = sqlx::query(statement).execute(&mut *savepoint).await.unwrap_err();
        assert_eq!(error.as_database_error().unwrap().code().as_deref(), Some("23505"), "{statement}");
        savepoint.rollback().await.unwrap();
    }
}
