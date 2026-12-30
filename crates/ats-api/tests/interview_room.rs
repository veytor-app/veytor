//! The disabled room exposes the same contract without touching candidate data.
mod common;

use ats_core::{auth::OrgRole, testing};
use common::{AuthApp, send, session_request};

#[tokio::test]
async fn disabled_interviewer_rejects_all_operations_before_processing_content() {
    let app = AuthApp::new().await;
    let (org, unit) = testing::create_organization(&app.pool, "room-disabled").await;
    let owner =
        testing::insert_user(&app.pool, org, "owner@example.test", OrgRole::Owner, None).await;
    let token = common::session_for(&app.pool, org, owner).await;
    let id = uuid::Uuid::new_v4();
    let staff = format!("/v1/business-units/{unit}");
    let room = "/v1/interview-room";
    let digest = testing::TenantDigest::for_tables(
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
    let fake = std::sync::Arc::new(ats_core::ai::fake::FakeProvider::new());
    let gateway = testing::ai_feature::fake_gateway(fake.clone(), app.clock.clone());
    let router = app.router_with_gateway(gateway);
    let before = digest.read(&app.pool).await;
    let jobs = testing::system_scalar(&app.pool, "SELECT count(*)::text FROM underway.task").await;
    for (method, path) in [
        ("GET", room.to_owned()),
        ("POST", format!("{room}/consent")),
        ("POST", format!("{room}/opt-out")),
        ("POST", format!("{room}/attempts")),
        ("POST", format!("{room}/attempts/{id}/answers")),
        ("POST", format!("{room}/attempts/{id}/end")),
        ("PUT", format!("{room}/attempts/{id}/recording")),
    ] {
        let response = send(&router, session_request(method, &path, None, None)).await;
        assert_eq!(response.status, 403, "{method} {path}");
        assert!(
            response.json()["type"]
                .as_str()
                .unwrap()
                .ends_with("enterprise-feature")
        );
        if method != "GET" {
            let mut request = session_request(method, &path, None, None);
            request.headers_mut().remove("origin");
            let rejected = send(&router, request).await;
            assert_eq!(rejected.status, 403);
            assert!(
                rejected.json()["type"]
                    .as_str()
                    .unwrap()
                    .ends_with("csrf-rejected")
            );
        }
    }
    for (method, path) in [
        (
            "POST",
            format!("{staff}/applications/{id}/recorded-interviews/ai"),
        ),
        ("POST", format!("{staff}/recorded-interviews/{id}/resend")),
        ("POST", format!("{staff}/recorded-interviews/{id}/cancel")),
        ("GET", format!("{staff}/recorded-interviews/{id}/attempts")),
    ] {
        let response = send(&router, session_request(method, &path, Some(&token), None)).await;
        assert_eq!(response.status, 403, "{method} {path}");
        assert!(
            response.json()["type"]
                .as_str()
                .unwrap()
                .ends_with("enterprise-feature")
        );
        assert_eq!(
            send(&router, session_request(method, &path, None, None))
                .await
                .status,
            401
        );
    }
    assert!(fake.requests().is_empty());
    assert_eq!(digest.read(&app.pool).await, before);
    assert_eq!(
        testing::system_scalar(&app.pool, "SELECT count(*)::text FROM underway.task").await,
        jobs
    );
}

#[derive(Debug)]
struct FixedInterviewer;

impl ats_core::extensions::interviewer::AiInterviewer for FixedInterviewer {
    fn available(&self) -> bool {
        true
    }

    fn staff<'a>(
        &'a self,
        _: &'a ats_core::auth::sessions::StaffPrincipal,
        _: ats_core::ids::BusinessUnitId,
        operation: ats_core::extensions::interviewer::StaffOperation,
    ) -> ats_core::storage::BoxFuture<
        'a,
        Result<
            ats_core::extensions::interviewer::StaffResult,
            ats_core::extensions::interviewer::Error,
        >,
    > {
        use ats_core::extensions::interviewer::*;
        Box::pin(async move {
            match operation {
                StaffOperation::Invite(_, input) => {
                    assert_eq!((input.question_count, input.expires_in_days), (5, 7));
                    Err(Error::AlreadyOpen)
                }
                StaffOperation::Attempts(_) => {
                    Ok(StaffResult::Attempts(AttemptHistory { items: vec![] }))
                }
                _ => Err(Error::StateConflict),
            }
        })
    }

    fn room<'a>(
        &'a self,
        token: &'a str,
        operation: ats_core::extensions::interviewer::RoomOperation,
    ) -> ats_core::storage::BoxFuture<
        'a,
        Result<
            ats_core::extensions::interviewer::RoomResult,
            ats_core::extensions::interviewer::Error,
        >,
    > {
        use ats_core::extensions::interviewer::*;
        Box::pin(async move {
            if token != "fixture" {
                return Err(Error::InvalidToken);
            }
            match operation {
                RoomOperation::OptOut => Ok(RoomResult::OptedOut(OptOut {
                    status: OptedOut::OptedOut,
                })),
                RoomOperation::Start(StartAttempt {
                    mode: AttemptMode::Practice,
                }) => Err(Error::AttemptsExhausted),
                _ => Err(Error::StateConflict),
            }
        })
    }
}

#[tokio::test]
async fn interviewer_dispatch_uses_the_link_and_staff_dispatch_uses_the_session() {
    let app = AuthApp::new().await;
    let (org, unit) = testing::create_organization(&app.pool, "room-dispatch").await;
    let owner =
        testing::insert_user(&app.pool, org, "owner@example.test", OrgRole::Owner, None).await;
    let session = common::session_for(&app.pool, org, owner).await;
    let mut state = common::state(app.pool.clone()).with_clock(app.clock.clone());
    state.auth.public_origin = Some(common::ORIGIN.to_owned());
    state.extensions.interviewer = std::sync::Arc::new(FixedInterviewer);
    let router = ats_api::app::router(state, Default::default());
    let id = uuid::Uuid::new_v4();
    let path = format!("/v1/business-units/{unit}/applications/{id}/recorded-interviews/ai");
    let body = serde_json::json!({"stage_id":id});
    let response = send(
        &router,
        session_request("POST", &path, Some(&session), Some(&body)),
    )
    .await;
    assert_eq!(response.status, 409);
    assert!(
        response.json()["type"]
            .as_str()
            .unwrap()
            .ends_with("interview-already-open")
    );
    let path = "/v1/interview-room/opt-out";
    for value in [
        "Bearer fixture",
        "Interview invalid",
        "Interview fixture fixture",
    ] {
        let mut request = session_request("POST", path, None, None);
        request
            .headers_mut()
            .insert("authorization", value.parse().unwrap());
        let response = send(&router, request).await;
        assert_eq!(response.status, 401);
        assert!(
            response.json()["type"]
                .as_str()
                .unwrap()
                .ends_with("invalid-token")
        );
    }
    let mut request = session_request("POST", path, None, None);
    request
        .headers_mut()
        .insert("authorization", "Interview fixture".parse().unwrap());
    let response = send(&router, request).await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json(), serde_json::json!({"status":"opted_out"}));
}
