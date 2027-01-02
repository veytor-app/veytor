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
