//! Exercise both credentialed projections against the same dormant submission.

use std::time::Duration;

use ats_core::assessments::credential::AssessmentLinkKey;
use ats_core::assessments::deadline::Status;
use ats_core::assessments::runner::{self, RunnerError};
use ats_core::db;
use ats_core::ids::UserId;
use ats_core::testing::{self, TestDatabase, pipeline::insert_application};
use serde_json::json;
use uuid::Uuid;

#[tokio::test]
async fn reads_bind_one_issuance_and_never_project_the_scoring_snapshot() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "runner-read").await;
    let actor = UserId::new();
    let at = "2026-01-01T00:00:00Z".parse().unwrap();
    let email = "reader@example.test";
    let candidate =
        testing::insert_candidate(&pool, org, unit, actor, "Candidate", email, at).await;
    let app = insert_application(&pool, org, unit, candidate, actor, at).await;
    let template = Uuid::new_v4();
    let submission = Uuid::new_v4();
    let question = Uuid::new_v4();
    let option = Uuid::new_v4();
    let questions = json!([{"id":question,"type":"single_choice","prompt":"Choose one",
        "options":[{"id":option,"label":"First","correct":true},{"id":Uuid::new_v4(),"label":"Second"}],
        "points":10}]);
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO assessment_templates
        (id, organization_id, business_unit_id, kind, title, language, instructions, questions, created_by, created_at, updated_at)
        VALUES ($1,$2,$3,'questionnaire','Sample','en-US','',$4,$5,now(),now())")
        .bind(template).bind(org.as_uuid()).bind(unit.as_uuid()).bind(questions)
        .bind(json!({"kind":"user","id":actor})).execute(&mut *tx).await.unwrap();
    sqlx::query(
        "INSERT INTO assessment_submissions
        (id,organization_id,business_unit_id,job_id,application_id,candidate_id,template_id,kind,
        template_snapshot,invited_stage_id,invited_transition_id,expires_at,recipient_email_sha256,
        invitation_email,invited_by,created_at,updated_at)
        SELECT $1,t.organization_id,t.business_unit_id,$2,$3,$4,t.id,t.kind,to_jsonb(t),$5,$6,
        now()+interval '7 days',$7,'sent',t.created_by,now(),now()
        FROM assessment_templates t WHERE t.organization_id=$8 AND t.id=$9",
    )
    .bind(submission)
    .bind(app.job_id)
    .bind(app.application_id)
    .bind(candidate.as_uuid())
    .bind(app.applied_stage_id)
    .bind(app.transition_id)
    .bind(runner::recipient_digest(email))
    .bind(org.as_uuid())
    .bind(template)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let key = AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap();
    let token = key.issue(submission, 1);
    let ip = "203.0.113.1".parse().unwrap();
    let timeout = Duration::from_secs(2);
    let current = |token| runner::current(&pool, &key, token, ip, timeout, "https://example.test");
    let status = |token| runner::submit_status(&pool, &key, token, ip, timeout);
    let invitation = serde_json::to_value(current(&token).await.unwrap()).unwrap();
    assert!(invitation.get("items").is_none() && invitation.get("answers").is_none());
    assert!(status(&token).await.unwrap().status == Status::Invited);
    let update = |sql: &'static str| {
        let pool = &pool;
        async move {
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
                .bind(org.to_string())
                .execute(&mut *tx)
                .await
                .unwrap();
            sqlx::query(sql)
                .bind(org.as_uuid())
                .bind(submission)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
    };
    // A worker need not mark the invitation expired for the database clock to reject it.
    update(
        "UPDATE assessment_submissions SET expires_at=clock_timestamp()
        WHERE organization_id=$1 AND id=$2",
    )
    .await;
    assert!(matches!(current(&token).await, Err(RunnerError::Invalid)));
    assert!(matches!(status(&token).await, Err(RunnerError::Invalid)));
    update(
        "UPDATE assessment_submissions SET expires_at=clock_timestamp()+interval '7 days'
        WHERE organization_id=$1 AND id=$2",
    )
    .await;
    update("UPDATE assessment_submissions SET status='started', started_at=now(), deadline_at=expires_at,
        notice_version=1, notice_sha256=repeat('a',64) WHERE organization_id=$1 AND id=$2").await;
    let started = serde_json::to_value(current(&token).await.unwrap()).unwrap();
    assert_eq!(started["answers"], json!({}));
    assert_eq!(
        started["items"][0]["options"][0],
        json!({"id":option,"label":"First"})
    );
    let clock = serde_json::to_value(status(&token).await.unwrap()).unwrap();
    assert_eq!(clock.as_object().unwrap().len(), 3);
    assert_eq!(clock["deadline_at"], started["deadline_at"]);
    update(
        "UPDATE assessment_submissions SET template_snapshot=jsonb_set(template_snapshot,
        '{questions,0,options,0,correct}', 'false') WHERE organization_id=$1 AND id=$2",
    )
    .await;
    let changed = serde_json::to_value(current(&token).await.unwrap()).unwrap();
    assert_eq!(changed["items"], started["items"]);
    update("UPDATE assessment_submissions SET link_version=2 WHERE organization_id=$1 AND id=$2")
        .await;
    assert!(matches!(current(&token).await, Err(RunnerError::Invalid)));
    assert!(matches!(status(&token).await, Err(RunnerError::Invalid)));
    let replacement = key.issue(submission, 2);
    assert!(current(&replacement).await.is_ok());
    update(
        "UPDATE assessment_submissions SET recipient_email_sha256=repeat('0',64)
        WHERE organization_id=$1 AND id=$2",
    )
    .await;
    assert!(matches!(
        current(&replacement).await,
        Err(RunnerError::Invalid)
    ));
    assert!(matches!(
        status(&replacement).await,
        Err(RunnerError::Invalid)
    ));

    let provider = ats_core::privacy::registry::PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"assessment_submissions"))
        .unwrap();
    let reference = ats_core::privacy::registry::CandidateRef {
        business_unit_id: unit,
        candidate_id: candidate,
        at,
    };
    let keys = ats_core::privacy::registry::CurrentKeys::default();
    let (foreign, _) = testing::create_organization(&pool, "runner-foreign").await;
    let mut tx = testing::tenant_tx(&pool, foreign).await;
    provider.erase(&mut tx, &reference, &keys).await.unwrap();
    tx.commit().await.unwrap();
    update("UPDATE assessment_submissions SET recipient_email_sha256=NULL, invitation_email='shared',
        shared_at=now(), answers=jsonb_build_object(template_snapshot #>> '{questions,0,id}',
            jsonb_build_object('revision',1,'option_id',template_snapshot #>> '{questions,0,options,0,id}')),
        answers_saved_at=now() WHERE organization_id=$1 AND id=$2").await;
    assert!(current(&replacement).await.is_ok());
    let mut tx = testing::tenant_tx(&pool, org).await;
    provider.erase(&mut tx, &reference, &keys).await.unwrap();
    tx.commit().await.unwrap();
    assert!(matches!(
        current(&replacement).await,
        Err(RunnerError::Invalid)
    ));
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let erased: bool = sqlx::query_scalar(
        "SELECT status='cancelled' AND cancel_reason='candidate_erased'
        AND answers='{}' AND answers_saved_at IS NULL AND results_erased_at IS NOT NULL
        FROM assessment_submissions WHERE organization_id=$1 AND business_unit_id=$2 AND id=$3",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(submission)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert!(erased);
    tx.rollback().await.unwrap();
}
