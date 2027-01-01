mod common;

#[tokio::test]
async fn default_enterprise_interviewer_is_disabled() {
    let app = common::EnterpriseApp::new().await;
    let digest = ats_core::testing::TenantDigest::for_tables(
        [
            "interviews",
            "interview_attempts",
            "interview_turns",
            "privacy_consents",
            "audit_logs",
            "ai_scoring_audit_logs",
        ]
        .map(str::to_owned)
        .to_vec(),
    );
    let before = digest.read(&app.pool).await;
    let jobs =
        ats_core::testing::system_scalar(&app.pool, "SELECT count(*)::text FROM underway.task")
            .await;
    let id = uuid::Uuid::new_v4();
    let unit = app.unit;
    let room = "/v1/interview-room";
    for (method, path) in [
        ("GET", room.to_owned()),
        ("POST", format!("{room}/consent")),
        ("POST", format!("{room}/opt-out")),
        ("POST", format!("{room}/attempts")),
        ("POST", format!("{room}/attempts/{id}/answers")),
        ("POST", format!("{room}/attempts/{id}/end")),
        ("PUT", format!("{room}/attempts/{id}/recording")),
        (
            "POST",
            format!("/v1/business-units/{unit}/applications/{id}/recorded-interviews/ai"),
        ),
        (
            "POST",
            format!("/v1/business-units/{unit}/recorded-interviews/{id}/resend"),
        ),
        (
            "POST",
            format!("/v1/business-units/{unit}/recorded-interviews/{id}/cancel"),
        ),
        (
            "GET",
            format!("/v1/business-units/{unit}/recorded-interviews/{id}/attempts"),
        ),
    ] {
        let session = path
            .starts_with("/v1/business-units/")
            .then_some(app.owner_session.as_str());
        let response = app
            .send(method, &path, session, serde_json::Value::Null)
            .await;
        common::assert_problem(&response, 403, "enterprise-feature");
    }
    assert_eq!(digest.read(&app.pool).await, before);
    assert_eq!(
        ats_core::testing::system_scalar(&app.pool, "SELECT count(*)::text FROM underway.task")
            .await,
        jobs
    );
}

use ats_core::{
    extensions::interviewer::Error,
    ids::{ApplicationId, InterviewId},
    testing::{self, pipeline},
};
use ats_ee::interviewer::{RoomKey, authenticate};
use uuid::Uuid;

async fn invitation(app: &common::EnterpriseApp) -> (InterviewId, ApplicationId) {
    let candidate = testing::insert_candidate(
        &app.pool,
        app.organization,
        app.unit,
        app.owner,
        "Candidate",
        "candidate@example.test",
        common::now(),
    )
    .await;
    let fixture = pipeline::insert_application(
        &app.pool,
        app.organization,
        app.unit,
        candidate,
        app.owner,
        common::now(),
    )
    .await;
    let id = InterviewId::new();
    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
    sqlx::query(
        "INSERT INTO interviews
        (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
         stage_id, kind, status, locale, created_by, question_count, created_at, expires_at)
        VALUES ($1,$2,$3,$4,$5,$6,$7,'ai_autonomous_voice','invited','en-US',$8,5,
                clock_timestamp(),clock_timestamp() + interval '7 days')",
    )
    .bind(id.as_uuid())
    .bind(app.organization.as_uuid())
    .bind(app.unit.as_uuid())
    .bind(fixture.job_id)
    .bind(fixture.application_id)
    .bind(candidate.as_uuid())
    .bind(fixture.interview_stage_id)
    .bind(app.owner.as_uuid())
    .execute(tx.conn())
    .await
    .unwrap();
    tx.commit().await.unwrap();
    (id, ApplicationId::from_uuid(fixture.application_id))
}

#[tokio::test]
async fn room_link_binds_the_organization_and_version() {
    let app = common::EnterpriseApp::new().await;
    let (id, _) = invitation(&app).await;
    let key = RoomKey::new([7; 32]);
    let token = key.token(app.organization, id, 1);
    let auth = format!("Interview {token}");
    let link = authenticate(&app.pool, &key, &auth).await.unwrap();
    assert_eq!(link.interview_id(), id);
    let other = ats_core::ids::OrganizationId::from_uuid(Uuid::new_v4());
    for invalid in [
        String::new(),
        format!("Bearer {token}"),
        format!("Interview {token}="),
        format!("Interview {}", key.token(other, id, 1)),
        format!("Interview {}", key.token(app.organization, id, 2)),
        format!(
            "Interview {}",
            key.token(app.organization, InterviewId::new(), 1)
        ),
        format!(
            "Interview {}",
            RoomKey::new([8; 32]).token(app.organization, id, 1)
        ),
    ] {
        assert!(matches!(
            authenticate(&app.pool, &key, &invalid).await,
            Err(Error::InvalidToken)
        ));
    }
}
