//! Room dispatch and the disabled contract in both editions.
mod common;

use ats_core::{
    ai::{Clock, ManualClock},
    auth::OrgRole,
    extensions::interviewer::Error,
    ids::{InterviewId, OrganizationId},
    interviews::room::{RoomKey, admit, authenticate},
    testing::{self, pipeline},
};
use axum::body::{Body, Bytes};
use common::{AuthApp, send, session_request};
use futures_util::{StreamExt, stream};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, mpsc};
use uuid::Uuid;

fn key() -> RoomKey {
    RoomKey::new([7; 32])
}

struct Invited {
    org: OrganizationId,
    id: InterviewId,
    auth: String,
}

async fn invited(app: &AuthApp, slug: &str) -> Invited {
    let (org, unit) = testing::create_organization(&app.pool, slug).await;
    let owner =
        testing::insert_user(&app.pool, org, "owner@example.test", OrgRole::Owner, None).await;
    let now = app.clock.now();
    let candidate = testing::insert_candidate(
        &app.pool,
        org,
        unit,
        owner,
        "Candidate",
        "candidate@example.test",
        now,
    )
    .await;
    let fixture = pipeline::insert_application(&app.pool, org, unit, candidate, owner, now).await;
    let id = InterviewId::new();
    let (job, application, stage) = (
        fixture.job_id,
        fixture.application_id,
        fixture.interview_stage_id,
    );
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO interviews
        (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
         stage_id, kind, status, locale, created_by, question_count, created_at, expires_at)
        VALUES ('{id}','{org}','{unit}','{job}','{application}','{candidate}','{stage}',
                'ai_autonomous_voice','invited','en-US','{owner}',5,
                clock_timestamp(),clock_timestamp() + interval '7 days')"
        ),
    )
    .await;
    tx.commit().await.unwrap();
    Invited {
        org,
        id,
        auth: format!("Interview {}", key().token(org, id, 1)),
    }
}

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
    calls: AtomicUsize,
    first_chunk: Notify,
    recording: std::sync::Mutex<Vec<u8>>,
    clock: Arc<ManualClock>,
    failure: Option<Error>,
}

impl ats_core::extensions::interviewer::AiInterviewer for FixedInterviewer {
    fn available(&self) -> bool {
        true
    }

    fn deliver_opt_out<'a>(
        &'a self,
        _: ats_core::interviews::room::OptOutNotice,
    ) -> ats_core::storage::BoxFuture<'a, Result<(), ats_core::extensions::interviewer::Error>>
    {
        Box::pin(async { Err(ats_core::extensions::interviewer::Error::Disabled) })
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
        _: ats_core::interviews::room::RoomLink,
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
            self.calls.fetch_add(1, Ordering::SeqCst);
            match operation {
                RoomOperation::Recording(_, mut upload) => {
                    assert_eq!(upload.limit, 64 * 1024 * 1024);
                    assert_eq!(upload.content_type, "audio/webm");
                    while let Some(chunk) = upload.body.next().await {
                        let chunk = chunk.map_err(|_| Error::Unavailable)?;
                        self.recording.lock().unwrap().extend(chunk);
                        self.first_chunk.notify_one();
                    }
                    Ok(RoomResult::Recorded)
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
    let link = invited(&app, "room-link").await;
    let path = "/v1/interview-room/opt-out";
    for value in [
        link.auth.replace("Interview", "Bearer"),
        "Interview invalid".to_owned(),
        format!("{} again", link.auth),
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
        .insert("authorization", link.auth.parse().unwrap());
    let response = send(&router, request).await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json(), serde_json::json!({"status":"opted_out"}));
}

#[tokio::test]
async fn room_limits_the_peer_or_the_last_untrusted_hop() {
    let app = AuthApp::new().await;
    let link = invited(&app, "room-peer").await;
    let mut state = common::state(app.pool.clone()).with_clock(app.clock.clone());
    state.auth.trusted_proxies = vec!["10.0.0.0/8".parse().unwrap()];
    state.interview_link_key = Some(key());
    state.extensions.interviewer = provider(&app, None);
    let router = ats_api::app::router(state, Default::default());
    // Use up the window of one address, then see which requests share it.
    for _ in 0..120 {
        let refused = admit(
            &app.pool,
            &key(),
            "invalid",
            "198.51.100.2".parse().unwrap(),
            app.clock.now(),
        )
        .await;
        assert!(matches!(refused, Err(Error::InvalidToken)));
    }
    for (peer, status) in [("192.0.2.1", 409), ("10.0.0.1", 429)] {
        let mut request = session_request("GET", "/v1/interview-room", None, None);
        request
            .headers_mut()
            .insert("authorization", link.auth.parse().unwrap());
        request.headers_mut().insert(
            "x-forwarded-for",
            "203.0.113.9, 198.51.100.2, 10.0.0.2".parse().unwrap(),
        );
        let response = send(&router, common::from_peer(request, peer)).await;
        assert_eq!(response.status, status, "{peer}");
    }
}

fn answer_request(auth: &str) -> axum::http::Request<axum::body::Body> {
    let id = uuid::Uuid::new_v4();
    let mut request = session_request(
        "POST",
        &format!("/v1/interview-room/attempts/{id}/answers"),
        None,
        None,
    );
    request
        .headers_mut()
        .insert("authorization", auth.parse().unwrap());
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
    let link = invited(&app, "room-receipt").await;
    for (seconds, status) in [(29, 200), (30, 200), (31, 409)] {
        app.clock
            .set(jiff::Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(seconds));
        let response = send(&router, answer_request(&link.auth)).await;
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

fn provider(app: &AuthApp, failure: Option<Error>) -> Arc<FixedInterviewer> {
    Arc::new(FixedInterviewer {
        calls: Default::default(),
        first_chunk: Default::default(),
        recording: Default::default(),
        clock: app.clock.clone(),
        failure,
    })
}

fn router_with(app: &AuthApp, service: Arc<FixedInterviewer>) -> axum::Router {
    let mut state = common::state(app.pool.clone()).with_clock(app.clock.clone());
    state.auth.public_origin = Some(common::ORIGIN.to_owned());
    state.interview_link_key = Some(key());
    state.extensions.interviewer = service;
    ats_api::app::router(state, Default::default())
}

fn room_router(app: &AuthApp, failure: Option<Error>) -> axum::Router {
    router_with(app, provider(app, failure))
}

#[tokio::test]
async fn answer_retries_distinguish_live_claims_temporary_failures_and_conflicts() {
    let app = AuthApp::new().await;
    let link = invited(&app, "room-retry").await;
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
        let response = send(
            &room_router(&app, Some(failure)),
            answer_request(&link.auth),
        )
        .await;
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

const PEER: &str = "198.51.100.9";

/// The answer and recording requests, with a body that records whether it was read.
fn unread_uploads(auth: Option<&str>) -> Vec<(axum::http::Request<Body>, Arc<AtomicBool>)> {
    let id = Uuid::new_v4();
    [
        ("POST", "answers", "multipart/form-data; boundary=room"),
        ("PUT", "recording", "audio/webm"),
    ]
    .into_iter()
    .map(|(method, last, content_type)| {
        let polled = Arc::new(AtomicBool::new(false));
        let seen = polled.clone();
        let mut request = session_request(
            method,
            &format!("/v1/interview-room/attempts/{id}/{last}"),
            None,
            None,
        );
        request
            .headers_mut()
            .insert("content-type", content_type.parse().unwrap());
        if let Some(auth) = auth {
            request
                .headers_mut()
                .insert("authorization", auth.parse().unwrap());
        }
        let body = Body::from_stream(stream::poll_fn(move |_| {
            seen.store(true, Ordering::SeqCst);
            std::task::Poll::Ready(None::<Result<Bytes, std::io::Error>>)
        }));
        (common::from_peer(request.map(|_| body), PEER), polled)
    })
    .collect()
}

async fn assert_unread(
    router: &axum::Router,
    service: &FixedInterviewer,
    auth: Option<&str>,
    status: u16,
    slug: &str,
) {
    for (request, polled) in unread_uploads(auth) {
        let response = send(router, request).await;
        assert_eq!(response.status, status, "{auth:?}");
        assert_eq!(
            response.json()["type"],
            format!("urn:talvoro:problem:{slug}")
        );
        assert!(!polled.load(Ordering::SeqCst), "body read for {auth:?}");
    }
    assert_eq!(service.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn room_refuses_a_bad_link_before_reading_the_body() {
    let app = AuthApp::new().await;
    let link = invited(&app, "room-unread").await;
    let service = provider(&app, None);
    let router = router_with(&app, service.clone());
    let token = |org, id, version| format!("Interview {}", key().token(org, id, version));
    let bad = [
        None,
        Some("Interview".to_owned()),
        Some("Interview malformed".to_owned()),
        Some(token(link.org, InterviewId::new(), 1)),
        Some(format!(
            "Interview {}",
            RoomKey::new([8; 32]).token(link.org, link.id, 1)
        )),
        Some(token(link.org, link.id, 2)),
        Some(token(OrganizationId::new(), link.id, 1)),
    ];
    for auth in &bad {
        assert_unread(&router, &service, auth.as_deref(), 401, "invalid-token").await;
    }
    // Without a configured key no link opens the room.
    let mut state = common::state(app.pool.clone());
    state.auth.public_origin = Some(common::ORIGIN.to_owned());
    state.extensions.interviewer = service.clone();
    let keyless = ats_api::app::router(state, Default::default());
    assert_unread(&keyless, &service, Some(&link.auth), 401, "invalid-token").await;
}

#[tokio::test]
async fn room_limits_invalid_ips_and_verified_interviews_before_reading_the_body() {
    let app = AuthApp::new().await;
    let link = invited(&app, "room-limits").await;
    let service = provider(&app, None);
    let router = router_with(&app, service.clone());
    let token = link.auth.strip_prefix("Interview ").unwrap();
    let now = app.clock.now();
    // Invalid tokens use up the address's window and never the interview's.
    let forged = RoomKey::new([8; 32]).token(link.org, link.id, 1);
    let attacker = "192.0.2.200".parse().unwrap();
    for _ in 0..120 {
        let refused = admit(&app.pool, &key(), &forged, attacker, now).await;
        assert!(matches!(refused, Err(Error::InvalidToken)));
    }
    assert!(matches!(
        admit(&app.pool, &key(), token, attacker, now).await,
        Err(Error::RateLimited(_))
    ));
    for n in 0..600u16 {
        let ip = std::net::Ipv4Addr::new(192, 0, 2, 1 + (n / 120) as u8).into();
        admit(&app.pool, &key(), token, ip, now).await.unwrap();
    }
    // The interview's window is full, from an address with room left.
    assert_unread(&router, &service, Some(&link.auth), 429, "rate-limited").await;
    // Then fill the request's own address; a valid and a forged link now answer alike.
    let peer = PEER.parse().unwrap();
    for _ in 0..120 {
        let _ = admit(&app.pool, &key(), &forged, peer, now).await;
    }
    for auth in [&link.auth, &format!("Interview {forged}")] {
        assert_unread(&router, &service, Some(auth), 429, "rate-limited").await;
    }
}

#[tokio::test]
async fn room_link_binds_the_organization_and_version() {
    let app = AuthApp::new().await;
    let link = invited(&app, "room-binds").await;
    let token = link.auth.strip_prefix("Interview ").unwrap();
    let verified = authenticate(&app.pool, &key(), token).await.unwrap();
    assert_eq!(verified.interview_id(), link.id);
    assert_eq!(verified.organization_id(), link.org);
    for invalid in [
        String::new(),
        format!("Bearer {token}"),
        format!("{token}="),
        key().token(OrganizationId::new(), link.id, 1),
        key().token(link.org, link.id, 2),
        key().token(link.org, InterviewId::new(), 1),
        RoomKey::new([8; 32]).token(link.org, link.id, 1),
    ] {
        assert!(matches!(
            authenticate(&app.pool, &key(), &invalid).await,
            Err(Error::InvalidToken)
        ));
    }
}

proptest::proptest! {
    #[test]
    fn room_tokens_bind_each_tenant(
        org in proptest::prelude::any::<[u8; 16]>(),
        other in proptest::prelude::any::<[u8; 16]>(),
        id in proptest::prelude::any::<[u8; 16]>(),
        version in 1..=i32::MAX
    ) {
        proptest::prop_assume!(org != other);
        let id = InterviewId::from_uuid(Uuid::from_bytes(id));
        let token = |org| key().token(OrganizationId::from_uuid(Uuid::from_bytes(org)), id, version);
        proptest::prop_assert_ne!(token(org), token(other));
    }
}

fn recording_request(auth: &str, body: Body) -> axum::http::Request<Body> {
    let id = Uuid::new_v4();
    let mut request = session_request(
        "PUT",
        &format!("/v1/interview-room/attempts/{id}/recording"),
        None,
        None,
    );
    let headers = request.headers_mut();
    headers.insert("authorization", auth.parse().unwrap());
    headers.insert("content-type", "audio/webm".parse().unwrap());
    request.map(|_| body)
}

#[tokio::test]
async fn room_recording_reaches_the_provider_while_the_client_is_still_sending() {
    let app = AuthApp::new().await;
    let link = invited(&app, "room-stream").await;
    let service = provider(&app, None);
    let router = router_with(&app, service.clone());
    let (sender, receiver) = mpsc::channel::<&'static str>(1);
    let body = Body::from_stream(stream::unfold(receiver, |mut receiver| async {
        let chunk = receiver.recv().await?;
        Some((Ok::<_, std::io::Error>(Bytes::from(chunk)), receiver))
    }));
    let client = async {
        sender.send("first ").await.unwrap();
        tokio::time::timeout(Duration::from_secs(30), service.first_chunk.notified())
            .await
            .expect("the provider must receive the first chunk before the last is sent");
        sender.send("last").await.unwrap();
        drop(sender);
    };
    let (response, ()) = tokio::join!(send(&router, recording_request(&link.auth, body)), client);
    assert_eq!(response.status, 204);
    assert_eq!(*service.recording.lock().unwrap(), b"first last");
}

#[tokio::test]
async fn room_recording_refuses_a_missing_type_and_a_declared_size_unread() {
    let app = AuthApp::new().await;
    let link = invited(&app, "room-declared").await;
    let service = provider(&app, None);
    let router = router_with(&app, service.clone());
    for (header, value, status) in [
        ("content-type", None, 415),
        (
            "content-length",
            Some((64 * 1024 * 1024 + 1).to_string()),
            413,
        ),
    ] {
        let polled = Arc::new(AtomicBool::new(false));
        let seen = polled.clone();
        let body = Body::from_stream(stream::poll_fn(move |_| {
            seen.store(true, Ordering::SeqCst);
            std::task::Poll::Ready(None::<Result<Bytes, std::io::Error>>)
        }));
        let mut request = recording_request(&link.auth, body);
        match value {
            Some(value) => request.headers_mut().insert(header, value.parse().unwrap()),
            None => request.headers_mut().remove(header),
        };
        assert_eq!(send(&router, request).await.status, status);
        assert!(!polled.load(Ordering::SeqCst));
    }
    assert_eq!(service.calls.load(Ordering::SeqCst), 0);
}
