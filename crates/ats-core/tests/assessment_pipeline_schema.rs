//! Upgrade the pipeline in place, with existing history and runs (§9 S3).

use ats_core::db::{self, MIGRATOR};
use ats_core::ids::OrganizationId;
use ats_core::testing::{self, TestDatabase, pipeline::insert_application};
use sqlx::{PgPool, migrate::Migrator};
use std::borrow::Cow;
use uuid::Uuid;

const MIGRATION: i64 = 20270102001800;

async fn protections(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT concat(relname, relacl, relrowsecurity, relforcerowsecurity, pg_get_triggerdef(t.oid))
         FROM pg_class c LEFT JOIN pg_trigger t ON t.tgrelid = c.oid AND NOT t.tgisinternal
         WHERE c.oid IN ('stage_transitions'::regclass, 'stage_automation_runs'::regclass)
         ORDER BY relname, t.tgname")
        .fetch_all(pool).await.unwrap()
}

async fn scoped(pool: &PgPool, org: OrganizationId) -> sqlx::Transaction<'_, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn transition(
    pool: &PgPool,
    org: OrganizationId,
    origin: Uuid,
    principal: serde_json::Value,
) -> Result<Uuid, sqlx::Error> {
    let mut tx = scoped(pool, org).await;
    let id = sqlx::query_scalar(
        "INSERT INTO stage_transitions
          (id, organization_id, business_unit_id, job_id, application_id, to_stage_id, moved_by, moved_at)
         SELECT gen_random_uuid(), organization_id, business_unit_id, job_id, application_id, to_stage_id, $3, clock_timestamp()
         FROM stage_transitions WHERE organization_id = $1 AND id = $2 RETURNING id")
        .bind(org.as_uuid()).bind(origin).bind(principal).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(id)
}

async fn run(
    pool: &PgPool,
    org: OrganizationId,
    transition: Uuid,
    kind: &str,
    recipient: Option<Uuid>,
    status: &str,
    outcome: Option<&str>,
) -> Result<Uuid, sqlx::Error> {
    let mut tx = scoped(pool, org).await;
    let id = sqlx::query_scalar(
        "INSERT INTO stage_automation_runs
          (organization_id, business_unit_id, application_id, transition_id, automation_id,
           automation_json, recipient_user_id, status, outcome_code, completed_at)
         SELECT organization_id, business_unit_id, application_id, id, gen_random_uuid(),
                jsonb_build_object('type', $3::text), $4, $5, $6, now()
         FROM stage_transitions WHERE organization_id = $1 AND id = $2 RETURNING id",
    )
    .bind(org.as_uuid())
    .bind(transition)
    .bind(kind)
    .bind(recipient)
    .bind(status)
    .bind(outcome)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

fn check_violation(result: Result<Uuid, sqlx::Error>) {
    assert_eq!(
        result
            .unwrap_err()
            .as_database_error()
            .unwrap()
            .code()
            .as_deref(),
        Some("23514")
    );
}

#[tokio::test]
async fn assessment_upgrade_extends_only_the_pipeline_vocabulary() {
    use serde_json::json;
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    Migrator {
        migrations: Cow::Owned(
            MIGRATOR
                .iter()
                .filter(|m| m.version < MIGRATION)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();
    let (org, unit) = testing::create_organization(&pool, "assessment-pipeline").await;
    let (foreign, _) = testing::create_organization(&pool, "assessment-foreign").await;
    let at = "2026-01-01T00:00:00Z".parse().unwrap();
    let user = testing::insert_user(
        &pool,
        org,
        "owner@example.test",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        user,
        "Example",
        "example@example.test",
        at,
    )
    .await;
    let origin = insert_application(&pool, org, unit, candidate, user, at)
        .await
        .transition_id;
    let id = Uuid::new_v4();
    let assessment = json!({"kind":"assessment","id":id});
    for kind in ["user", "candidate", "api_key"] {
        transition(&pool, org, origin, json!({"kind":kind,"id":id}))
            .await
            .unwrap();
    }
    let old = run(
        &pool,
        org,
        origin,
        "send_candidate_email",
        None,
        "skipped",
        Some("shared_record"),
    )
    .await
    .unwrap();
    let before = protections(&pool).await;
    assert!(
        before
            .iter()
            .any(|row| row.contains("stage_transitions_append_only"))
    );
    assert!(
        before
            .iter()
            .any(|row| row.contains("stage_transitions_no_truncate"))
    );
    check_violation(transition(&pool, org, origin, assessment.clone()).await);
    check_violation(run(&pool, org, origin, "send_assessment", None, "sent", None).await);
    MIGRATOR.run(&pool).await.unwrap();
    assert_eq!(protections(&pool).await, before);
    let moved = transition(&pool, org, origin, assessment).await.unwrap();
    for invalid in [
        json!({"kind":"assessment","id":null}),
        json!({"kind":"assessment","id":"bad"}),
        json!({"kind":"assessment","id":id,"extra":true}),
        json!({"kind":"automated","id":id}),
    ] {
        check_violation(transition(&pool, org, origin, invalid).await);
    }
    for reason in [
        "stage_left",
        "candidate_erased",
        "no_email",
        "no_recipient",
        "shared_record",
        "already_sent",
        "template_archived",
        "compliance_blocked",
        "result_voided",
    ] {
        run(
            &pool,
            org,
            moved,
            "send_assessment",
            None,
            "skipped",
            Some(reason),
        )
        .await
        .unwrap();
    }
    run(&pool, org, moved, "send_assessment", None, "sent", None)
        .await
        .unwrap();
    run(
        &pool,
        org,
        moved,
        "notify_users",
        Some(user.as_uuid()),
        "failed",
        Some("send_failed"),
    )
    .await
    .unwrap();
    for (kind, recipient, status, outcome) in [
        ("send_assessment", Some(id), "sent", None),
        ("notify_users", None, "sent", None),
        ("send_candidate_email", Some(id), "sent", None),
        ("unknown", None, "sent", None),
        ("send_assessment", None, "skipped", None),
        ("send_assessment", None, "skipped", Some("unknown")),
        ("send_assessment", None, "failed", Some("already_sent")),
        ("send_assessment", None, "sent", Some("result_voided")),
    ] {
        check_violation(run(&pool, org, moved, kind, recipient, status, outcome).await);
    }
    for (scope, count) in [(org, 1), (foreign, 0)] {
        let mut tx = scoped(&pool, scope).await;
        for (table, key) in [("stage_transitions", moved), ("stage_automation_runs", old)] {
            let visible: i64 =
                sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE id = $1"))
                    .bind(key)
                    .fetch_one(&mut *tx)
                    .await
                    .unwrap();
            assert_eq!(visible, count);
        }
    }
}
