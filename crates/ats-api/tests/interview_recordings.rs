//! Staff recording requests through the authenticated API.
mod common;

use ats_api::app::{AuthConfig, LayerConfig};
use ats_core::auth::OrgRole;
use ats_core::country_packs::{NoticeLocale, Purpose};
use ats_core::ids::{
    ApplicationId, BusinessUnitId, CandidateId, ConsentId, InterviewId, OrganizationId,
    PipelineStageId, UserId,
};
use ats_core::interviews::transcripts::{self, Access, Upload};
use ats_core::interviews::webvtt;
use ats_core::privacy::consents::{ConsentAction, ConsentRecord, ConsentSource, NoticeIdentity};
use ats_core::storage::{ConfiguredStore, LocalFsObjectStore, ObjectStore, S3ObjectStore};
use ats_core::{repo, testing};
use axum::Router;
use axum::body::Body;
use axum::http::StatusCode;
use common::AuthApp;
use std::sync::Arc;
use tower::ServiceExt;

const MP4: &[u8] = b"\x00\x00\x00\x10ftypisom\x00\x00\x00\x00";

#[tokio::test]
async fn staff_recordings_check_type_and_serve_private_ranges() {
    let app = AuthApp::new().await;
    let files = tempfile::tempdir().unwrap();
    let store = LocalFsObjectStore::new(
        files.path().to_path_buf(),
        vec![1; 32].into(),
        1024,
        app.clock.clone(),
    );
    check_playback(
        app,
        OrganizationId::new(),
        ConfiguredStore::Local(Arc::new(store)),
    )
    .await;
}

#[tokio::test]
async fn staff_recordings_and_portal_exports_use_the_same_ranges_on_s3() {
    let app = AuthApp::new().await;
    let prefix = testing::s3::S3TestPrefix::new();
    let store = S3ObjectStore::new(prefix.settings(), 1024, app.clock.clone()).unwrap();
    check_playback(
        app,
        OrganizationId::from_uuid(prefix.organization_id()),
        ConfiguredStore::S3(Arc::new(store)),
    )
    .await;
}

/// The router with the store, one with a small upload limit, and the store itself. A function
/// of its own, so that the copies of `AppState` stay out of the playback test's stack frame.
fn routers(app: &AuthApp, store: ConfiguredStore) -> (Router, Router, Arc<dyn ObjectStore>) {
    let state = common::state(app.pool.clone())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(common::ORIGIN.to_owned()),
            ..AuthConfig::default()
        })
        .with_storage(store);
    let objects = state.storage.as_ref().unwrap().store();
    let mut limited = state.clone();
    limited.interview_recording_max_bytes = 64;
    (
        ats_api::app::router(state, LayerConfig::default()),
        ats_api::app::router(limited, LayerConfig::default()),
        objects,
    )
}

struct FailedUploads<'a> {
    app: &'a AuthApp,
    router: &'a Router,
    limited: &'a Router,
    objects: &'a Arc<dyn ObjectStore>,
    org: OrganizationId,
    session: &'a str,
    path: &'a str,
    now: jiff::Timestamp,
}

/// Uploads that are too large, interrupted or stalled past their deadlines leave nothing
/// behind. Returns the answer to the interrupted one.
async fn check_failed_uploads(uploads: FailedUploads<'_>) -> String {
    let FailedUploads {
        app,
        router,
        limited,
        objects,
        org,
        session,
        path,
        now,
    } = uploads;
    let pool = app.pool.clone();
    let mut request = common::session_request("PUT", path, Some(session), None);
    request
        .headers_mut()
        .insert("content-type", "video/mp4".parse().unwrap());
    *request.body_mut() = Body::from_stream(futures_util::stream::iter([
        Ok::<_, std::io::Error>(MP4),
        Ok(&[0; 49][..]),
    ]));
    assert_eq!(
        common::send(limited, request).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let mut request = common::session_request("PUT", path, Some(session), None);
    request
        .headers_mut()
        .insert("content-type", "video/mp4".parse().unwrap());
    let mut prefix = MP4.to_vec();
    prefix.resize(4096, 0);
    *request.body_mut() = Body::from_stream(futures_util::stream::iter([
        Ok(prefix),
        Err(std::io::Error::other("interrupted upload")),
    ]));
    // Use the normal limit to let the store start its write before the stream fails.
    let interrupted = common::send(router, request).await;
    assert!(!interrupted.status.is_success());
    let pending = testing::system_scalar(
        &pool,
        "SELECT count(*)::text FROM interview_pending_uploads",
    )
    .await
    .unwrap();
    assert_eq!(pending, "3");
    let deadlines = testing::system_scalar(&pool, "SELECT count(*)::text FROM object_deletions d
        JOIN interview_pending_uploads p ON p.organization_id = d.organization_id AND p.object_key = d.object_key
        WHERE d.due_at - p.created_at IN (interval '24 hours', interval '25 hours')").await.unwrap();
    assert_eq!(deadlines, "6");
    // Advance both sweep deadlines while the client has yet to send its first bytes.
    let mut stalled = common::session_request("PUT", path, Some(session), None);
    stalled
        .headers_mut()
        .insert("content-type", "video/mp4".parse().unwrap());
    let clock = app.clock.clone();
    let sweep_pool = pool.clone();
    let sweep_store = objects.clone();
    *stalled.body_mut() = Body::from_stream(futures_util::stream::once(async move {
        for hours in [24, 25] {
            clock.set(
                now.checked_add(jiff::SignedDuration::from_hours(hours))
                    .unwrap(),
            );
            ats_core::privacy::jobs::delete_due_objects(
                &sweep_pool,
                Some(sweep_store.as_ref()),
                &ats_core::repo::object_deletions::DueClock::Injected(clock.clone()),
                ats_core::privacy::jobs::DeleteDueObjects {
                    organization_id: org.as_uuid(),
                },
            )
            .await
            .unwrap();
        }
        Ok::<_, std::io::Error>(MP4)
    }));
    assert!(!common::send(router, stalled).await.status.is_success());
    assert_eq!(
        testing::system_scalar(
            &pool,
            "SELECT count(*)::text FROM interview_pending_uploads"
        )
        .await
        .unwrap(),
        "0"
    );
    let late = testing::system_scalar(
        &pool,
        "SELECT object_key FROM object_deletions WHERE reason = 'disposed'",
    )
    .await
    .unwrap();
    let late_key = ats_core::storage::ObjectKey::parse_stored(&late).unwrap();
    assert_eq!(objects.get_range(&late_key, 0, 15).await.unwrap(), MP4);
    interrupted.text
}

struct Erased<'a> {
    app: &'a AuthApp,
    router: &'a Router,
    objects: &'a Arc<dyn ObjectStore>,
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    owner: UserId,
    interview: InterviewId,
    session: &'a str,
    path: &'a str,
    link: &'a str,
    bytes: &'a [u8],
    now: jiff::Timestamp,
}

/// Erasure ends every way to the recording and deletes its object. Returns the two refusals.
async fn check_erasure(erased: Erased<'_>) -> [String; 2] {
    use ats_core::privacy::jobs::{DeleteDueObjects, delete_due_objects};
    use ats_core::repo::object_deletions::DueClock;
    let Erased {
        app,
        router,
        objects,
        org,
        unit,
        candidate,
        owner,
        interview: next,
        session,
        path: next_path,
        link: live,
        bytes,
        now,
    } = erased;
    let pool = app.pool.clone();
    let key = testing::system_scalar(&pool, &format!("SELECT recording_object_key FROM interviews WHERE organization_id = '{org}' AND id = '{next}'")).await.unwrap();
    let erasure = ats_core::privacy::erasure::Erasure::new(pool.clone(), testing::digest_keys());
    erasure.prepare().await.unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    // Keep the full erasure workflow off the playback test's stack.
    let receipt = Box::pin(
        erasure.erase(
            &mut tx,
            &ats_core::privacy::registry::CandidateRef {
                business_unit_id: unit,
                candidate_id: candidate,
                at: now
                    .checked_add(jiff::SignedDuration::from_hours(366 * 24))
                    .unwrap(),
            },
            ats_core::privacy::erasure::Requester::Staff(owner),
            None,
        ),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        receipt.status,
        ats_core::privacy::erasure::ErasureStatus::Completed
    );
    assert_eq!(
        common::get(router, live).await.status,
        StatusCode::NOT_FOUND
    );
    let queued = testing::system_scalar(&pool, &format!("SELECT object_key FROM object_deletions WHERE organization_id = '{org}' AND erasure_request_id = '{}'", receipt.request_id)).await.unwrap();
    assert_eq!(queued, key);
    let denied = common::call(router, "GET", next_path, session, None).await;
    assert_eq!(denied.status, StatusCode::NOT_FOUND);
    let portal_denied = common::get(router, live).await;
    assert_eq!(portal_denied.status, StatusCode::NOT_FOUND);
    let object = ats_core::storage::ObjectKey::parse_stored(&key).unwrap();
    assert_eq!(
        objects
            .get_range(&object, 0, bytes.len() as u64 - 1)
            .await
            .unwrap(),
        bytes
    );
    let job = DeleteDueObjects {
        organization_id: org.as_uuid(),
    };
    let drained = delete_due_objects(&pool, Some(objects.as_ref()), &DueClock::Database, job)
        .await
        .unwrap();
    assert!(drained >= 1);
    assert!(objects.get_range(&object, 0, 15).await.is_err());
    [denied.text, portal_denied.text]
}

/// Synchronous and separate: these locals would otherwise widen the scenario's poll frame past
/// a test thread's stack.
fn assert_synthesis_matches_contract(
    staff_json: &serde_json::Value,
    json: &serde_json::Value,
    completed: &serde_json::Value,
    text: &str,
) {
    let schemas =
        serde_json::to_value(ats_api::openapi::document()).unwrap()["components"]["schemas"]
            .clone();
    let schema = |name: &str| {
        let mut root = schemas[name].clone();
        root["components"] = serde_json::json!({"schemas": schemas});
        ats_core::ai::JsonSchema::new(root).unwrap()
    };
    assert!(schemas["ExportRecordedInterview"]["properties"]["synthesis"].is_object());
    let recorded = schema("ExportRecordedInterview");
    for document in [staff_json, json] {
        let entry = &document["recorded_interviews"][0];
        assert!(recorded.is_valid(entry), "{:?}", recorded.violations(entry));
    }
    let evidence = &completed["items"][0]["evidence"][0];
    assert_eq!(
        evidence["citations"][0],
        serde_json::json!({"segment_id":1,"start_ms":0,"end_ms":1000,"quote":text})
    );
    assert!(schema("Evidence").is_valid(evidence));
    assert!(schema("InterviewSynthesis").is_valid(completed));
    assert_eq!(
        json["recorded_interviews"][0]["synthesis"]["items"],
        completed["items"]
    );
}

/// A helper's future, built in the helper's own frame: the scenario holds only the pointer.
type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + 'a>>;

struct Requests<'a> {
    router: &'a axum::Router,
    pool: &'a sqlx::PgPool,
    session: &'a str,
    org: OrganizationId,
    access: Access,
    interview: ats_core::ids::InterviewId,
    job: ats_core::ids::JobId,
    stage: PipelineStageId,
    now: jiff::Timestamp,
    label: &'a str,
    text: &'a str,
}

/// Requests a draft as staff: refused until the roles and a template exist, then pending once.
fn request_draft(requests: Requests<'_>) -> BoxFuture<'_, ()> {
    Box::pin(async move {
        let Requests {
            router,
            pool,
            session,
            org,
            access,
            interview,
            job,
            stage,
            now,
            label,
            text,
        } = requests;
        let unit = access.unit;
        let synthesis =
            format!("/v1/business-units/{unit}/recorded-interviews/{interview}/synthesis");
        let synthesis_request = |method| {
            common::send(
                router,
                common::session_request(method, &synthesis, Some(session), None),
            )
        };
        assert_eq!(synthesis_request("GET").await.status, StatusCode::NOT_FOUND);
        assert_eq!(synthesis_request("POST").await.status, StatusCode::CONFLICT);
        let mut tx = testing::tenant_tx(pool, org).await;
        let roles = [
            (label, ats_core::interviews::SpeakerRole::Candidate),
            ("Lee", ats_core::interviews::SpeakerRole::Interviewer),
        ];
        transcripts::set_roles(&mut tx, access, interview, &roles, &|| now)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let missing = synthesis_request("POST").await;
        assert_eq!(missing.status, StatusCode::CONFLICT);
        assert!(
            missing.json()["type"]
                .as_str()
                .unwrap()
                .ends_with("synthesis-unavailable")
        );
        let mut tx = testing::tenant_tx(pool, org).await;
        ats_core::scorecards::templates::put(
            &mut tx,
            unit,
            job,
            stage,
            vec![ats_core::jobs::drafts::AttributeInput {
                id: None,
                name: "Design".into(),
                description: "Reason about tradeoffs".into(),
                criterion_id: None,
            }],
            now,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let pending = synthesis_request("POST").await;
        assert_eq!(pending.status, StatusCode::ACCEPTED);
        assert_eq!(pending.json()["status"], "pending");
        assert_eq!(synthesis_request("POST").await.json(), pending.json());
        let response = synthesis_request("GET").await;
        assert_eq!(response.status, StatusCode::OK);
        let draft = response.json();
        assert_eq!(draft["id"], pending.json()["id"]);
        assert_eq!(draft["template"][0]["name"], "Design");
        assert!(draft["template"][0].get("criterion_id").is_none());
        assert_eq!(draft["items"], serde_json::Value::Null);
        assert_eq!(draft["dropped_items"], 0);
        assert_eq!(draft["truncated"], false);
        assert!(!draft.to_string().contains(text));
        assert!(!draft.to_string().contains(label));
    })
}

/// Runs the pending draft's job with a scripted answer citing the candidate, and reads it back.
fn complete_draft<'a>(
    app: &'a AuthApp,
    router: &'a axum::Router,
    session: &'a str,
    org: OrganizationId,
    unit: ats_core::ids::BusinessUnitId,
    interview: ats_core::ids::InterviewId,
    text: &'a str,
) -> BoxFuture<'a, serde_json::Value> {
    Box::pin(async move {
        let pool = app.pool.clone();
        let synthesis =
            format!("/v1/business-units/{unit}/recorded-interviews/{interview}/synthesis");
        let read = || {
            common::send(
                router,
                common::session_request("GET", &synthesis, Some(session), None),
            )
        };
        let current = read().await.json();
        let fake = Arc::new(ats_core::ai::fake::FakeProvider::new());
        fake.respond_for(ats_core::interviews::synthesis::PURPOSE, serde_json::json!({"attributes":[{
        "attribute_id":current["template"][0]["id"], "suggested_rating":"yes",
        "evidence":[{"statement":"Design","polarity":"supporting","citations":[{"segment_id":1,"quote":text}]}]
    }]}));
        let gateway = testing::ai_feature::fake_gateway(fake, app.clock.clone())
            .with_authorization_pool(pool.clone());
        ats_core::interviews::synthesis::run(
            &pool,
            &gateway,
            app.clock.as_ref(),
            ats_core::interviews::synthesis::Input {
                organization_id: org.as_uuid(),
                business_unit_id: unit.as_uuid(),
                interview_id: interview.as_uuid(),
                synthesis_id: serde_json::from_value(current["id"].clone()).unwrap(),
            },
        )
        .await
        .unwrap();
        read().await.json()
    })
}

async fn check_playback(app: AuthApp, org: OrganizationId, store: ConfiguredStore) {
    let logs = common::CapturedLogs::default();
    let _capture = logs.install();
    let pool = app.pool.clone();
    let unit = testing::create_organization_with_id(&pool, org, "recorded-interviews").await;
    let owner = testing::insert_user(&pool, org, "owner@example.test", OrgRole::Owner, None).await;
    let now = common::start_time();
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        owner,
        "Candidate",
        "person@example.test",
        now,
    )
    .await;
    let fixture =
        testing::pipeline::insert_application(&pool, org, unit, candidate, owner, now).await;
    let access = Access {
        unit,
        user: owner,
        read: true,
        manage: true,
    };
    let label = format!("speaker-{id}", id = uuid::Uuid::new_v4());
    let text = format!("transcript-{id}", id = uuid::Uuid::new_v4());
    let mut upload = Upload {
        application: ApplicationId::from_uuid(fixture.application_id),
        stage: PipelineStageId::from_uuid(fixture.interview_stage_id),
        interviewer: owner,
        cues: webvtt::parse(b"WEBVTT\n\n00:00.000 --> 00:01.000\nAlex: First point\n\n00:01.000 --> 00:02.000\nLee: Second point\n").unwrap(),
    };
    upload.cues[0].label = Some(Arc::from(label.as_str()));
    upload.cues[0].text = text.clone();
    let mut tx = testing::tenant_tx(&pool, org).await;
    repo::privacy_consents::append(
        &mut tx,
        &ConsentRecord {
            id: ConsentId::new(),
            business_unit_id: unit,
            candidate_id: candidate,
            purpose: Purpose::InterviewRecording,
            action: ConsentAction::Granted,
            notice: NoticeIdentity {
                pack: "us".into(),
                version: 1,
                locale: NoticeLocale::EnUs,
                sha256: "0".repeat(64),
            },
            source: ConsentSource::Portal,
            evidence_message_id: Some("person@example.test".into()),
            expires_at: None,
            occurred_at: now,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let mut tx = testing::tenant_tx(&pool, org).await;
    let id = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let session = common::session_for(&pool, org, owner).await;
    let (router, limited, objects) = routers(&app, store);
    let path = format!("/v1/business-units/{unit}/recorded-interviews/{id}/recording");
    // The default router has no store. A missing media type must fail before
    // storage is needed and leave no upload or cleanup intent behind.
    let missing_type = common::session_request("PUT", &path, Some(&session), None);
    let response = common::send(&app.router, missing_type).await;
    assert_eq!(response.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let reservations = testing::system_scalar(
        &pool,
        "SELECT ((SELECT count(*) FROM interview_pending_uploads) + (SELECT count(*) FROM object_deletions))::text",
    )
    .await
    .unwrap();
    assert_eq!(reservations, "0");

    let transcript = format!("/v1/business-units/{unit}/recorded-interviews/{id}/transcript");
    let waiting = common::send(
        &router,
        common::session_request("GET", &transcript, Some(&session), None),
    )
    .await;
    assert_eq!(waiting.status, StatusCode::CONFLICT);
    assert_eq!(waiting.json()["detail"], "awaiting_speakers");
    // Boxed, here and below: inline, these steps overflow a test thread's stack.
    request_draft(Requests {
        router: &router,
        pool: &pool,
        session: &session,
        org,
        access,
        interview: id,
        job: ats_core::ids::JobId::from_uuid(fixture.job_id),
        stage: upload.stage,
        now,
        label: &label,
        text: &text,
    })
    .await;
    let put = |media: &'static str| {
        let mut request = common::session_request("PUT", &path, Some(&session), None);
        request
            .headers_mut()
            .insert("content-type", media.parse().unwrap());
        *request.body_mut() = Body::from(MP4);
        common::send(&router, request)
    };
    assert_eq!(
        put("video/webm").await.status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let interrupted = Box::pin(check_failed_uploads(FailedUploads {
        app: &app,
        router: &router,
        limited: &limited,
        objects: &objects,
        org,
        session: &session,
        path: &path,
        now,
    }))
    .await;
    app.clock.set(now);
    let attached = put("video/mp4").await;
    assert_eq!(attached.status, StatusCode::OK);
    assert_eq!(attached.json()["recording"]["size_bytes"], 16);
    assert_eq!(put("video/mp4").await.status, StatusCode::CONFLICT);
    let full = common::call(&router, "GET", &path, &session, None).await;
    assert_eq!(full.status, StatusCode::OK);
    assert_eq!(full.text.as_bytes(), MP4);
    assert_eq!(full.headers["cache-control"], "no-store");
    let mut request = common::session_request("GET", &path, Some(&session), None);
    request
        .headers_mut()
        .insert("range", "bytes=4-7".parse().unwrap());
    let range = common::send(&router, request).await;
    assert_eq!(range.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(range.headers["content-range"], "bytes 4-7/16");
    assert_eq!(range.text, "ftyp");
    for value in ["bytes=16-", "bytes=1-0", "bytes=0-2,4-7", "bytes=-0"] {
        let mut request = common::session_request("GET", &path, Some(&session), None);
        request
            .headers_mut()
            .insert("range", value.parse().unwrap());
        let rejected = common::send(&router, request).await;
        assert_eq!(rejected.status, StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(rejected.headers["content-range"], "bytes */16");
    }
    let mut tx = testing::tenant_tx(&pool, org).await;
    transcripts::set_roles(
        &mut tx,
        access,
        id,
        &[
            (&label, ats_core::interviews::SpeakerRole::Candidate),
            ("Lee", ats_core::interviews::SpeakerRole::Interviewer),
        ],
        &|| now,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let completed = complete_draft(&app, &router, &session, org, unit, id, &text).await;
    let staff = common::call(
        &router,
        "POST",
        &format!("/v1/business-units/{unit}/candidates/{candidate}/export"),
        &session,
        None,
    )
    .await;
    assert_eq!(staff.status, StatusCode::OK);
    assert!(!staff.text.contains("/v1/files/"));
    assert!(!staff.text.contains("orgs/"));
    assert!(!staff.text.contains("/v1/export-files/"));
    let (_, portal) = common::portal::insert_portal_session(
        &pool,
        org,
        unit,
        candidate,
        "person@example.test",
        now,
    )
    .await;
    let export = common::portal::portal_call(
        &router,
        "GET",
        "/v1/portal/export",
        portal.cookie_value(),
        None,
    )
    .await;
    assert_eq!(export.status, StatusCode::OK);
    assert!(!export.text.contains("/v1/files/"));
    assert!(!export.text.contains("orgs/"));
    let json = export.json();
    for response in [&staff, &export] {
        assert!(response.text.contains(&text));
        assert!(!response.text.contains(&label));
    }
    let staff_json = staff.json();
    assert_eq!(
        staff_json["recorded_interviews"][0]["synthesis"]["status"],
        "completed"
    );
    assert_eq!(
        json["recorded_interviews"][0]["synthesis"]["status"],
        "completed"
    );
    assert_synthesis_matches_contract(&staff_json, &json, &completed, &text);
    let metadata = &staff_json["recorded_interviews"][0]["recording"];
    assert_eq!(metadata["content_type"], "video/mp4");
    assert_eq!(metadata["size_bytes"], MP4.len());
    assert_eq!(metadata["duration_ms"], 2000);
    assert_eq!(metadata["sha256"].as_str().unwrap().len(), 64);
    assert!(metadata.get("url").is_none());
    let mut portal_metadata = json["recorded_interviews"][0]["recording"].clone();
    portal_metadata.as_object_mut().unwrap().remove("url");
    assert_eq!(&portal_metadata, metadata);
    let link = json["recorded_interviews"][0]["recording"]["url"]
        .as_str()
        .unwrap();
    assert!(link.starts_with("/v1/export-files/interview-recording/"));
    let mut tx = testing::tenant_tx(&pool, org).await;
    // Exports use the test clock, but the bearer link expires on the database clock.
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE privacy_requests SET completed_at = clock_timestamp()
        WHERE organization_id = '{org}' AND candidate_id = '{candidate}' AND kind = 'export'"
        ),
    )
    .await;
    tx.commit().await.unwrap();
    let mut active = Vec::new();
    for uri in [&path[..], link, &path[..], link] {
        let request = common::session_request("GET", uri, Some(&session), None);
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        active.push(response);
    }
    for uri in [&path[..], link] {
        let request = common::session_request("GET", uri, Some(&session), None);
        let busy = common::send(&router, request).await;
        assert_eq!(busy.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(busy.headers["retry-after"], "1");
    }
    drop(active);
    let download = common::get(&router, link).await;
    assert_eq!(download.status, StatusCode::OK);
    assert_eq!(download.text.as_bytes(), MP4);
    let mut request = common::session_request("GET", link, None, None);
    request
        .headers_mut()
        .insert("range", "bytes=-4".parse().unwrap());
    let range = common::send(&router, request).await;
    assert_eq!(range.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(range.text.as_bytes(), &MP4[12..]);
    let mut tx = testing::tenant_tx(&pool, org).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE privacy_requests SET completed_at = clock_timestamp() - interval '1 hour'
        WHERE organization_id = '{org}' AND candidate_id = '{candidate}' AND kind = 'export'"
        ),
    )
    .await;
    tx.commit().await.unwrap();
    let expired = common::get(&router, link).await;
    assert_eq!(expired.status, StatusCode::NOT_FOUND);
    assert!(!expired.text.contains(link));
    let removed = common::call(&router, "DELETE", &path, &session, None).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
    assert_eq!(
        common::call(&router, "GET", &path, &session, None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let mut request = common::session_request("PUT", &path, Some(&session), None);
    request
        .headers_mut()
        .insert("content-type", "audio/webm".parse().unwrap());
    *request.body_mut() = Body::from(&b"\x1a\x45\xdf\xa3\x87\x42\x82\x84webm\x18\x53\x80\x67\xff\x16\x54\xae\x6b\x85\xae\x83\x83\x81\x02"[..]);
    let replacement = common::send(&router, request).await;
    assert_eq!(replacement.status, StatusCode::OK);
    assert_eq!(
        replacement.json()["recording"]["content_type"],
        "audio/webm"
    );
    let mut tx = testing::tenant_tx(&pool, org).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE privacy_requests SET completed_at = clock_timestamp()
         WHERE organization_id = '{org}' AND candidate_id = '{candidate}' AND kind = 'export'"
        ),
    )
    .await;
    tx.commit().await.unwrap();
    assert_eq!(
        common::get(&router, link).await.status,
        StatusCode::NOT_FOUND
    );
    use ats_core::privacy::jobs::{DeleteDueObjects, delete_due_objects};
    use ats_core::repo::object_deletions::DueClock;
    let drain = || {
        delete_due_objects(
            &pool,
            Some(objects.as_ref()),
            &DueClock::Database,
            DeleteDueObjects {
                organization_id: org.as_uuid(),
            },
        )
    };
    assert!(drain().await.unwrap() >= 1);
    let replay = router
        .clone()
        .oneshot(common::session_request("GET", &path, Some(&session), None))
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::OK);
    let body = axum::body::to_bytes(replay.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(body.as_ref(), b"\x1a\x45\xdf\xa3\x87\x42\x82\x84webm\x18\x53\x80\x67\xff\x16\x54\xae\x6b\x85\xae\x83\x83\x81\x02");
    let fresh = common::portal::portal_call(
        &router,
        "GET",
        "/v1/portal/export",
        portal.cookie_value(),
        None,
    )
    .await
    .json();
    let live = fresh["recorded_interviews"][0]["recording"]["url"]
        .as_str()
        .unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE privacy_requests SET completed_at = clock_timestamp()
        WHERE organization_id = '{org}' AND candidate_id = '{candidate}' AND kind = 'export'"
        ),
    )
    .await;
    tx.commit().await.unwrap();
    let before_withdrawal = router
        .clone()
        .oneshot(common::session_request("GET", live, None, None))
        .await
        .unwrap();
    assert_eq!(before_withdrawal.status(), StatusCode::OK);
    drop(before_withdrawal);
    // A regrant cannot revive the previous grant's recording or bearer link.
    let mut tx = testing::tenant_tx(&pool, org).await;
    let mut record =
        repo::privacy_consents::latest(&mut tx, unit, candidate, Purpose::InterviewRecording)
            .await
            .unwrap()
            .unwrap();
    let withdrawal = ConsentId::new();
    for (consent, action) in [
        (withdrawal, ConsentAction::Withdrawn),
        (ConsentId::new(), ConsentAction::Granted),
    ] {
        record.id = consent;
        record.action = action;
        record.occurred_at =
            ats_core::privacy::consents::next_occurred_at(Some(record.occurred_at), now);
        repo::privacy_consents::append(&mut tx, &record)
            .await
            .unwrap();
    }
    let next = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    transcripts::set_roles(
        &mut tx,
        access,
        next,
        &[
            (&label, ats_core::interviews::SpeakerRole::Candidate),
            ("Lee", ats_core::interviews::SpeakerRole::Interviewer),
        ],
        &|| now,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        common::get(&router, live).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        common::call(&router, "GET", &path, &session, None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(put("video/mp4").await.status, StatusCode::NOT_FOUND);
    let next_path = format!("/v1/business-units/{unit}/recorded-interviews/{next}/recording");
    let mut request = common::session_request("PUT", &next_path, Some(&session), None);
    request
        .headers_mut()
        .insert("content-type", "video/mp4".parse().unwrap());
    let recording = format!("recording-{}", uuid::Uuid::new_v4());
    let mut bytes = MP4.to_vec();
    bytes.extend_from_slice(recording.as_bytes());
    *request.body_mut() = Body::from(bytes.clone());
    assert_eq!(common::send(&router, request).await.status, StatusCode::OK);
    let job = ats_core::interviews::privacy::PurgeConsent {
        organization_id: org.as_uuid(),
        business_unit_id: unit.as_uuid(),
        candidate_id: candidate.as_uuid(),
        withdrawal_id: withdrawal.as_uuid(),
    };
    for _ in 0..2 {
        ats_core::interviews::privacy::purge_consent(&pool, job, now)
            .await
            .unwrap();
    }
    assert_eq!(
        common::call(&router, "GET", &next_path, &session, None)
            .await
            .text
            .as_bytes(),
        bytes
    );
    let fresh = common::portal::portal_call(
        &router,
        "GET",
        "/v1/portal/export",
        portal.cookie_value(),
        None,
    )
    .await
    .json();
    let live = fresh["recorded_interviews"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == next.to_string())
        .unwrap()["recording"]["url"]
        .as_str()
        .unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE privacy_requests SET completed_at = clock_timestamp()
        WHERE organization_id = '{org}' AND candidate_id = '{candidate}' AND kind = 'export'"
        ),
    )
    .await;
    tx.commit().await.unwrap();
    assert_eq!(common::get(&router, live).await.status, StatusCode::OK);
    let [denied, portal_denied] = Box::pin(check_erasure(Erased {
        app: &app,
        router: &router,
        objects: &objects,
        org,
        unit,
        candidate,
        owner,
        interview: next,
        session: &session,
        path: &next_path,
        link: live,
        bytes: &bytes,
        now,
    }))
    .await;
    let mut checked = vec![
        logs.contents(),
        denied,
        portal_denied,
        waiting.text,
        interrupted,
    ];
    for table in [
        "interviews",
        "interview_transcript_segments",
        "interview_syntheses",
        "audit_logs",
        "ai_scoring_audit_logs",
    ] {
        checked.extend(testing::snapshot(&pool, table).await);
    }
    checked.extend(
        sqlx::query_scalar::<_, String>("SELECT input::text FROM underway.task")
            .fetch_all(&pool)
            .await
            .unwrap(),
    );
    for value in checked {
        for canary in [&label, &text, &recording] {
            assert!(!value.contains(canary));
        }
    }
}
