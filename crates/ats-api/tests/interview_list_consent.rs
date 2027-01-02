//! The consent state on the recorded interview list (interviews spec §9 S4 criterion 1). A
//! panelist has no `candidates.read`, so the list is where they learn it.
mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::country_packs::{NoticeLocale, Purpose};
use ats_core::ids::{ApplicationId, ConsentId, JobId, PipelineStageId};
use ats_core::interviews::transcripts::{self, Access, Upload};
use ats_core::interviews::webvtt;
use ats_core::privacy::consents::{ConsentAction, ConsentRecord, ConsentSource, NoticeIdentity};
use ats_core::{repo, testing};
use axum::http::StatusCode;
use common::AuthApp;

#[tokio::test]
async fn a_panelist_reads_the_consent_state_with_and_without_interviews() {
    let app = AuthApp::new().await;
    let pool = app.pool.clone();
    let router = app.router_on(&pool);
    let now = common::start_time();
    let org = ats_core::ids::OrganizationId::new();
    let unit = testing::create_organization_with_id(&pool, org, "list-consent").await;
    let owner = testing::insert_user(&pool, org, "owner@example.test", OrgRole::Owner, None).await;
    let mut users = Vec::new();
    for email in ["panelist@example.test", "other@example.test"] {
        let user = testing::insert_user(&pool, org, email, OrgRole::Member, None).await;
        testing::insert_membership(&pool, org, user, unit, BusinessUnitRole::Interviewer).await;
        users.push((user, common::session_for(&pool, org, user).await));
    }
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
    let application = ApplicationId::from_uuid(fixture.application_id);
    let stage = PipelineStageId::from_uuid(fixture.interview_stage_id);
    let (panelist, session) = users[0].clone();
    let mut tx = testing::tenant_tx(&pool, org).await;
    ats_core::scorecards::templates::put(
        &mut tx,
        unit,
        JobId::from_uuid(fixture.job_id),
        stage,
        vec![ats_core::jobs::drafts::AttributeInput {
            id: None,
            name: "Communication".into(),
            description: String::new(),
            criterion_id: None,
        }],
        now,
    )
    .await
    .unwrap();
    ats_core::scorecards::panel::set(
        &mut tx,
        unit,
        ats_core::scorecards::PanelChange {
            application,
            stage,
            user_ids: vec![panelist],
            requested_by: repo::candidates::CreatedBy::User(owner),
            at: now,
            trace_id: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let path = format!(
        "/v1/business-units/{unit}/applications/{}/recorded-interviews",
        fixture.application_id
    );
    let list = async |token: &str| common::call(&router, "GET", &path, token, None).await;
    let consent = async |action: ConsentAction, at| {
        let mut tx = testing::tenant_tx(&pool, org).await;
        repo::privacy_consents::append(
            &mut tx,
            &ConsentRecord {
                id: ConsentId::new(),
                business_unit_id: unit,
                candidate_id: candidate,
                purpose: Purpose::InterviewRecording,
                action,
                notice: NoticeIdentity {
                    pack: "us".into(),
                    version: 1,
                    locale: NoticeLocale::EnUs,
                    sha256: "0".repeat(64),
                },
                source: ConsentSource::Portal,
                evidence_message_id: Some("person@example.test".into()),
                expires_at: None,
                occurred_at: at,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    };

    let undecided = list(&session).await;
    assert_eq!(undecided.status, StatusCode::OK, "{}", undecided.text);
    assert_eq!(
        undecided.json(),
        serde_json::json!({"items": [], "consent": "none"})
    );

    consent(ConsentAction::Granted, now).await;
    assert_eq!(list(&session).await.json()["consent"], "active");

    let mut tx = testing::tenant_tx(&pool, org).await;
    let cues = webvtt::parse(b"WEBVTT\n\n00:00.000 --> 00:01.000\nAlex: First point\n").unwrap();
    transcripts::create(
        &mut tx,
        Access {
            unit,
            user: owner,
            read: true,
            manage: true,
        },
        &Upload {
            application,
            stage,
            interviewer: panelist,
            cues,
        },
        &|| now,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let with_items = list(&session).await.json();
    assert_eq!(with_items["items"].as_array().unwrap().len(), 1);
    assert_eq!(with_items["consent"], "active");

    consent(
        ConsentAction::Withdrawn,
        now.checked_add(jiff::SignedDuration::from_secs(1)).unwrap(),
    )
    .await;
    app.clock.advance(std::time::Duration::from_secs(2));
    assert_eq!(list(&session).await.json()["consent"], "withdrawn");

    let (_, unassigned) = users[1].clone();
    let refused = list(&unassigned).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text);
    assert!(!refused.text.contains("withdrawn"));
}
