//! Storage contract for the assessment invitation and its result (§5.2).

use ats_core::db;
use ats_core::ids::{OrganizationId, UserId};
use ats_core::testing::{self, TestDatabase, pipeline::insert_application};
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

async fn rejected(connection: &mut PgConnection, sql: &str, code: &str) {
    let mut savepoint = connection.begin().await.unwrap();
    let error = sqlx::query(sql).execute(&mut *savepoint).await.unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some(code)
    );
    savepoint.rollback().await.unwrap();
}

async fn insert_run(connection: &mut PgConnection, org: OrganizationId, transition: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO stage_automation_runs
            (organization_id, business_unit_id, application_id, transition_id, automation_id, automation_json)
         SELECT organization_id, business_unit_id, application_id, id, gen_random_uuid(),
                jsonb_build_object('type', 'send_candidate_email')
         FROM stage_transitions WHERE organization_id = $1 AND id = $2
         RETURNING id",
    )
    .bind(org.as_uuid())
    .bind(transition)
    .fetch_one(connection)
    .await
    .unwrap()
}

#[tokio::test]
async fn submission_belongs_to_one_application_and_frees_its_slot_only_on_expiry_or_cancellation() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "assessment-tenant").await;
    let (other, other_unit) = testing::create_organization(&pool, "other-tenant").await;
    let actor = UserId::new();
    let at = "2026-01-01T00:00:00Z".parse().unwrap();
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        actor,
        "Example Candidate",
        "first@example.test",
        at,
    )
    .await;
    let application = insert_application(&pool, org, unit, candidate, actor, at).await;
    let second = insert_application(&pool, org, unit, candidate, actor, at).await;
    let foreign_candidate = testing::insert_candidate(
        &pool,
        other,
        other_unit,
        actor,
        "Other Candidate",
        "other@example.test",
        at,
    )
    .await;
    let foreign = insert_application(&pool, other, other_unit, foreign_candidate, actor, at).await;
    let mut foreign_tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(other.to_string())
        .execute(&mut *foreign_tx)
        .await
        .unwrap();
    let foreign_run = insert_run(&mut *foreign_tx, other, foreign.transition_id).await;
    foreign_tx.commit().await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let template = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO assessment_templates
         (id, organization_id, business_unit_id, kind, title, language, instructions,
          instrument, questions, created_by, created_at, updated_at)
         VALUES ($1,$2,$3,'disc','DISC','en-US','','talvoro-disc-v1','[]',$4,now(),now())",
    )
    .bind(template)
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(serde_json::json!({"kind":"user","id":actor.as_uuid()}))
    .execute(&mut *tx)
    .await
    .unwrap();
    let insert = "INSERT INTO assessment_submissions
         (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
          template_id, kind, template_snapshot, invited_stage_id, invited_transition_id,
          expires_at, invitation_email, invited_by, created_at, updated_at)
         SELECT gen_random_uuid(), a.organization_id, a.business_unit_id, a.job_id, a.id,
                a.candidate_id, t.id, t.kind, to_jsonb(t), a.current_stage_id, s.id,
                now() + interval '7 days', 'no_email', a.created_by, now(), now()
         FROM applications a
         JOIN stage_transitions s ON s.organization_id = a.organization_id AND s.application_id = a.id
         JOIN assessment_templates t ON t.organization_id = a.organization_id AND t.business_unit_id = a.business_unit_id
         WHERE a.organization_id = $1 AND a.id = $2 AND t.id = $3";
    for status in ["expired", "cancelled", "invited"] {
        sqlx::query(insert)
            .bind(org.as_uuid())
            .bind(application.application_id)
            .bind(template)
            .execute(&mut *tx)
            .await
            .unwrap();
        if status != "invited" {
            sqlx::query(
                "UPDATE assessment_submissions SET status = $2, finalized_at = now(),
                         cancel_reason = CASE WHEN $2 = 'cancelled' THEN 'staff' END
                         WHERE organization_id = $1 AND status = 'invited'",
            )
            .bind(org.as_uuid())
            .bind(status)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
    }
    let mut duplicate = tx.begin().await.unwrap();
    let error = sqlx::query(insert)
        .bind(org.as_uuid())
        .bind(application.application_id)
        .bind(template)
        .execute(&mut *duplicate)
        .await
        .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("23505")
    );
    duplicate.rollback().await.unwrap();
    let later_transition = sqlx::query_scalar(
        "INSERT INTO stage_transitions
            (id, organization_id, business_unit_id, job_id, application_id, from_stage_id, to_stage_id,
             moved_by, moved_at)
         SELECT gen_random_uuid(), organization_id, business_unit_id, job_id, application_id,
                to_stage_id, $3, moved_by, now()
         FROM stage_transitions WHERE organization_id = $1 AND id = $2 RETURNING id",
    )
    .bind(org.as_uuid())
    .bind(application.transition_id)
    .bind(application.interview_stage_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let later_run = insert_run(&mut tx, org, later_transition).await;
    let valid_run = insert_run(&mut tx, org, application.transition_id).await;
    for run in [foreign_run, later_run] {
        rejected(
            &mut tx,
            &format!(
                "UPDATE assessment_submissions SET automation_run_id = '{run}'
             WHERE organization_id = '{}' AND status = 'invited'",
                org.as_uuid()
            ),
            "23503",
        )
        .await;
    }
    let assigned = sqlx::query(
        "UPDATE assessment_submissions SET automation_run_id = $2
         WHERE organization_id = $1 AND status = 'invited'",
    )
    .bind(org.as_uuid())
    .bind(valid_run)
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(assigned.rows_affected(), 1);
    rejected(
        &mut tx,
        &format!(
            "UPDATE assessment_submissions SET automation_run_id = '{valid_run}'
         WHERE organization_id = '{}' AND status = 'expired'",
            org.as_uuid()
        ),
        "23505",
    )
    .await;
    let wrong_transition = format!(
        "UPDATE assessment_submissions SET invited_transition_id = '{}'
        WHERE organization_id = '{}' AND status = 'invited'",
        second.transition_id,
        org.as_uuid()
    );
    rejected(&mut tx, &wrong_transition, "23503").await;
    for change in [
        "signing_generation = 2",
        "passing_score = 50",
        "progression = 'erased'",
        "results_erased_at = now(), disc_d = 10000, disc_i = 0, disc_s = 0, disc_c = 0",
    ] {
        rejected(
            &mut tx,
            &format!(
                "UPDATE assessment_submissions SET {change}
            WHERE organization_id = '{}' AND status = 'invited'",
                org.as_uuid()
            ),
            "23514",
        )
        .await;
    }
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(other.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM assessment_submissions WHERE organization_id = $1",
    )
    .bind(org.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(count, 0);
    tx.rollback().await.unwrap();
}
