//! Room dispatch and the disabled contract in both editions.
mod common;

use ats_core::{
    ai::{Clock, ManualClock},
    auth::OrgRole,
    extensions::interviewer::Error,
    testing,
};
use common::{AuthApp, send, session_request};
use std::{sync::Arc, time::Duration};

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
struct FixedInterviewer {
    peers: std::sync::Mutex<Vec<std::net::IpAddr>>,
    clock: Arc<ManualClock>,
    failure: Option<Error>,
}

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
                StaffOperation::Invite(id, input) => {
                    assert_eq!((input.question_count, input.expires_in_days), (5, 7));
                    Err(Error::AlreadyOpen(ats_core::ids::InterviewId::from_uuid(
                        id.as_uuid(),
                    )))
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
        client_ip: std::net::IpAddr,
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
                RoomOperation::Open => {
                    self.peers.lock().unwrap().push(client_ip);
                    Err(Error::StateConflict)
                }
                RoomOperation::Answer(id, clip) => {
                    if let Some(failure) = &self.failure {
                        return Err(failure.clone());
                    }
                    // Simulate a lock wait that carries even a timely answer past the grace period.
                    self.clock.advance(Duration::from_secs(5));
                    let deadline = jiff::Timestamp::UNIX_EPOCH;
                    if clip.received_at > deadline + jiff::SignedDuration::from_secs(30) {
                        return Err(Error::TimeOver);
                    }
                    Ok(RoomResult::Answer(Answer {
                        heard: "fixture".to_owned(),
                        next: None,
                        attempt: Attempt {
                            id: id.as_uuid(),
                            mode: AttemptMode::Practice,
                            number: 1,
                            status: AttemptStatus::Completed,
                            started_at: (deadline - jiff::SignedDuration::from_secs(120))
                                .to_string(),
                            deadline_at: deadline.to_string(),
                            server_now: self.clock.now().to_string(),
                            question: None,
                            answered: 1,
                            total: 1,
                        },
                    }))
                }
                RoomOperation::OptOut => Ok(RoomResult::OptedOut(OptOut {
                    status: OptedOut::OptedOut,
                })),
                RoomOperation::Start(StartAttempt {
                    mode: AttemptMode::Practice,
                }) => Err(Error::AttemptsExhausted {
                    mode: AttemptMode::Practice,
                    limit: 3,
                }),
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
    let router = room_router(&app, None);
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
    assert_eq!(response.json()["interview_id"], id.to_string());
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

#[tokio::test]
async fn room_dispatch_uses_the_peer_or_the_last_untrusted_hop() {
    let app = AuthApp::new().await;
    let mut state = common::state(app.pool.clone());
    state.auth.trusted_proxies = vec!["10.0.0.0/8".parse().unwrap()];
    let service = Arc::new(FixedInterviewer {
        peers: Default::default(),
        clock: app.clock.clone(),
        failure: None,
    });
    state.extensions.interviewer = service.clone();
    let router = ats_api::app::router(state, Default::default());
    for peer in ["192.0.2.1", "192.0.2.2", "10.0.0.1"] {
        let mut request = session_request("GET", "/v1/interview-room", None, None);
        request
            .headers_mut()
            .insert("authorization", "Interview fixture".parse().unwrap());
        request.headers_mut().insert(
            "x-forwarded-for",
            "203.0.113.9, 198.51.100.2, 10.0.0.2".parse().unwrap(),
        );
        let response = send(&router, common::from_peer(request, peer)).await;
        assert_eq!(response.status, 409);
    }
    let expected = ["192.0.2.1", "192.0.2.2", "198.51.100.2"]
        .map(|ip| ip.parse::<std::net::IpAddr>().unwrap());
    assert_eq!(*service.peers.lock().unwrap(), expected);
}

fn answer_request() -> axum::http::Request<axum::body::Body> {
    let id = uuid::Uuid::new_v4();
    let mut request = session_request(
        "POST",
        &format!("/v1/interview-room/attempts/{id}/answers"),
        None,
        None,
    );
    request
        .headers_mut()
        .insert("authorization", "Interview fixture".parse().unwrap());
    request.headers_mut().insert(
        "content-type",
        "multipart/form-data; boundary=room".parse().unwrap(),
    );
    let mut body = String::new();
    for (field, value) in [
        ("client_turn_id", id.to_string()),
        ("question_id", id.to_string()),
        ("start_ms", "0".to_owned()),
        ("end_ms", "1000".to_owned()),
    ] {
        body.push_str(&format!(
            "--room\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n{value}\r\n"
        ));
    }
    body.push_str("--room\r\nContent-Disposition: form-data; name=\"audio\"; filename=\"answer.webm\"\r\nContent-Type: audio/webm\r\n\r\nfixture\r\n--room--\r\n");
    request.map(|_| axum::body::Body::from(body))
}

#[tokio::test]
async fn answer_receipt_precedes_the_dispatch_delay_at_the_grace_boundary() {
    let app = AuthApp::new().await;
    let router = room_router(&app, None);
    for (seconds, status) in [(29, 200), (30, 200), (31, 409)] {
        app.clock
            .set(jiff::Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(seconds));
        let response = send(&router, answer_request()).await;
        assert_eq!(response.status, status);
        if status == 409 {
            assert_eq!(
                response.json()["type"],
                "urn:talvoro:problem:attempt-time-over"
            );
            assert!(!response.headers.contains_key("retry-after"));
        }
    }
}

fn room_router(app: &AuthApp, failure: Option<Error>) -> axum::Router {
    let mut state = common::state(app.pool.clone()).with_clock(app.clock.clone());
    state.auth.public_origin = Some(common::ORIGIN.to_owned());
    state.extensions.interviewer = Arc::new(FixedInterviewer {
        peers: Default::default(),
        clock: app.clock.clone(),
        failure,
    });
    ats_api::app::router(state, Default::default())
}

#[tokio::test]
async fn answer_retries_distinguish_live_claims_temporary_failures_and_conflicts() {
    let app = AuthApp::new().await;
    let cases = [
        (
            Error::TurnClaimed(Duration::from_millis(1500)),
            409,
            "interview-state-conflict",
            Some("2"),
        ),
        (
            Error::RetryableUnavailable(Duration::from_millis(250)),
            503,
            "service-unavailable",
            Some("1"),
        ),
        (
            Error::RetryableUnavailable(Duration::from_millis(3100)),
            503,
            "service-unavailable",
            Some("4"),
        ),
        (
            Error::RateLimited(Duration::from_secs(8)),
            429,
            "rate-limited",
            Some("8"),
        ),
        (Error::StateConflict, 409, "interview-state-conflict", None),
    ];
    for (failure, status, slug, delay) in cases {
        let response = send(&room_router(&app, Some(failure)), answer_request()).await;
        assert_eq!(response.status, status);
        assert_eq!(
            response.json()["type"],
            format!("urn:talvoro:problem:{slug}")
        );
        assert_eq!(
            response
                .headers
                .get("retry-after")
                .map(|value| value.to_str().unwrap()),
            delay
        );
    }
}

#[test]
fn answer_contract_documents_retry_headers() {
    let document: serde_json::Value = serde_json::from_str(&ats_api::openapi::to_json()).unwrap();
    let responses =
        &document["paths"]["/v1/interview-room/attempts/{attempt_id}/answers"]["post"]["responses"];
    for status in ["409", "429", "503"] {
        assert_eq!(
            responses[status]["headers"]["Retry-After"]["schema"]["type"],
            "integer"
        );
    }
}
