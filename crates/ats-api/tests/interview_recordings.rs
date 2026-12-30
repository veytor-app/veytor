//! Staff recording requests through the authenticated API.
mod common;

use ats_api::app::{AuthConfig, LayerConfig};
use ats_core::auth::OrgRole;
use ats_core::country_packs::{NoticeLocale, Purpose};
use ats_core::ids::{ApplicationId, ConsentId, OrganizationId, PipelineStageId};
use ats_core::interviews::transcripts::{self, Access, Upload};
use ats_core::interviews::webvtt;
use ats_core::privacy::consents::{ConsentAction, ConsentRecord, ConsentSource, NoticeIdentity};
use ats_core::storage::{ConfiguredStore, LocalFsObjectStore, S3ObjectStore};
use ats_core::{repo, testing};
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

async fn check_playback(app: AuthApp, org: OrganizationId, store: ConfiguredStore) {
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
    let upload = Upload {
        application: ApplicationId::from_uuid(fixture.application_id),
        stage: PipelineStageId::from_uuid(fixture.interview_stage_id),
        interviewer: owner,
        cues: webvtt::parse(b"WEBVTT\n\n00:00.000 --> 00:01.000\nAlex: First point\n\n00:01.000 --> 00:02.000\nLee: Second point\n").unwrap(),
    };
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
    let state = common::state(pool.clone())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(common::ORIGIN.to_owned()),
            ..AuthConfig::default()
        })
        .with_storage(store);
    let mut limited = state.clone();
    limited.interview_recording_max_bytes = 64;
    let limited = ats_api::app::router(limited, LayerConfig::default());
    let router = ats_api::app::router(state, LayerConfig::default());
    let path = format!("/v1/business-units/{unit}/recorded-interviews/{id}/recording");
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
    let mut request = common::session_request("PUT", &path, Some(&session), None);
    request
        .headers_mut()
        .insert("content-type", "video/mp4".parse().unwrap());
    *request.body_mut() = Body::from_stream(futures_util::stream::iter([
        Ok::<_, std::io::Error>(MP4),
        Ok(&[0; 49][..]),
    ]));
    assert_eq!(
        common::send(&limited, request).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let mut request = common::session_request("PUT", &path, Some(&session), None);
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
    let interrupted = common::send(&router, request).await;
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
    testing::anonymize_candidate(&pool, candidate, now).await;
    assert_eq!(
        common::call(&router, "GET", &path, &session, None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}
