//! Interview tests exercise the public panel writers and watch decision tables for changes.

use ats_core::ids::{JobId, OrganizationId};
use ats_core::interviews::transcripts::{Access, Upload};
use ats_core::jobs::{self, JobStatus, drafts::AttributeInput};
use ats_core::repo::candidates::CreatedBy;
use ats_core::scorecards::{PanelChange, panel, templates};
use ats_core::tenancy::TenantTx;
use ats_core::testing;
use jiff::Timestamp;
use sqlx::PgPool;

pub fn decision_digest() -> testing::TenantDigest {
    let mut watched = vec![
        "applications".into(),
        "stage_transitions".into(),
        "application_fit_evaluations".into(),
    ];
    watched.extend(
        ats_core::privacy::registry::PROVIDERS
            .iter()
            .flat_map(|provider| provider.tables())
            .filter(|table| table.starts_with("scorecard_"))
            .map(|table| table.to_string()),
    );
    assert!(watched.len() > 3);
    testing::TenantDigest::for_tables(watched)
}

pub async fn request(
    pool: &PgPool,
    org: OrganizationId,
    job: JobId,
    access: Access,
    upload: &Upload,
    now: Timestamp,
) -> TenantTx {
    jobs::testing::set_job_status(pool, job, JobStatus::Open, now).await;
    let mut tx = testing::tenant_tx(pool, org).await;
    templates::put(
        &mut tx,
        access.unit,
        job,
        upload.stage,
        vec![AttributeInput {
            id: Some(uuid::Uuid::new_v4()),
            name: "Communication".into(),
            description: String::new(),
            criterion_id: None,
        }],
        now,
    )
    .await
    .unwrap();
    panel::set(
        &mut tx,
        access.unit,
        change(access, upload, now, vec![access.user]),
    )
    .await
    .unwrap();
    tx
}

pub async fn remove(tx: &mut TenantTx, access: Access, upload: &Upload, now: Timestamp) {
    panel::set(tx, access.unit, change(access, upload, now, Vec::new()))
        .await
        .unwrap();
}

fn change(
    access: Access,
    upload: &Upload,
    now: Timestamp,
    user_ids: Vec<ats_core::ids::UserId>,
) -> PanelChange {
    PanelChange {
        application: upload.application,
        stage: upload.stage,
        user_ids,
        requested_by: CreatedBy::User(access.user),
        at: now,
        trace_id: None,
    }
}

#[tokio::test]
async fn synthesis_visibility_changes_only_after_the_readers_submission() {
    use ats_core::auth::{OrgRole, sessions};
    use ats_core::interviews::{SpeakerRole, synthesis, transcripts};
    use ats_core::scorecards::{Rating, Recommendation, Submission, submission};
    let (_db, pool, org, candidate, access, upload, now, job) = super::fixture().await;
    let peer = testing::insert_user(&pool, org, "peer@example.test", OrgRole::Admin, None).await;
    let manager =
        testing::insert_user(&pool, org, "manager@example.test", OrgRole::Admin, None).await;
    let mut tx = request(&pool, org, job, access, &upload, now).await;
    panel::set(
        &mut tx,
        access.unit,
        change(access, &upload, now, vec![access.user, peer]),
    )
    .await
    .unwrap();
    let id = transcripts::create(&mut tx, access, &upload, &|| now)
        .await
        .unwrap();
    let roles = [
        ("Alex", SpeakerRole::Candidate),
        ("Lee", SpeakerRole::Interviewer),
    ];
    transcripts::set_roles(&mut tx, access, id, &roles, &|| now)
        .await
        .unwrap();
    let owner = Access {
        read: false,
        manage: false,
        ..access
    };
    let draft = synthesis::read(&mut tx, owner, id).await.unwrap().unwrap();
    let reader = Access {
        user: peer,
        ..access
    };
    assert!(
        synthesis::read(&mut tx, reader, id)
            .await
            .unwrap()
            .is_none()
    );
    let outside = Access {
        user: manager,
        ..access
    };
    assert_eq!(
        synthesis::read(&mut tx, outside, id)
            .await
            .unwrap()
            .unwrap()
            .id,
        draft.id
    );
    tx.commit().await.unwrap();

    let token = testing::insert_session(&pool, org, peer, now).await;
    let principal = sessions::resolve(&pool, &token, now)
        .await
        .unwrap()
        .unwrap()
        .1
        .unwrap();
    let clock = std::sync::Arc::new(ats_core::ai::ManualClock::new(now));
    let fake = std::sync::Arc::new(ats_core::ai::fake::FakeProvider::new());
    fake.respond_for(
        synthesis::PURPOSE,
        serde_json::json!({"attributes":[{
            "attribute_id": draft.template[0].id, "suggested_rating":"yes",
            "evidence":[{"statement":"StaffExportCanary","polarity":"supporting",
                "citations":[{"segment_id":1,"quote":"First point"}]}]
        }]}),
    );
    let gateway = testing::ai_feature::fake_gateway(fake, clock.clone())
        .with_authorization_pool(pool.clone());
    synthesis::run(
        &pool,
        &gateway,
        clock.as_ref(),
        synthesis::Input {
            organization_id: org.as_uuid(),
            business_unit_id: access.unit.as_uuid(),
            interview_id: id.as_uuid(),
            synthesis_id: draft.id,
        },
    )
    .await
    .unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    let replacement = synthesis::request(&mut tx, access, id, &|| now)
        .await
        .unwrap();
    assert_ne!(replacement, draft.id);
    tx.commit().await.unwrap();
    synthesis::run(
        &pool,
        &gateway,
        clock.as_ref(),
        synthesis::Input {
            organization_id: org.as_uuid(),
            business_unit_id: access.unit.as_uuid(),
            interview_id: id.as_uuid(),
            synthesis_id: replacement,
        },
    )
    .await
    .unwrap();
    use ats_core::privacy::{ExportAudience, audit::Actor, registry};
    let reference = registry::CandidateRef {
        business_unit_id: access.unit,
        candidate_id: candidate,
        at: now,
    };
    let keys = testing::digest_keys();
    let context = registry::ExportContext {
        keys: &keys,
        store: None,
        clock: clock.as_ref(),
        white_label_rpo: false,
        share_grant: None,
    };
    let mut tx = testing::tenant_tx(&pool, org).await;
    let staff = testing::export_document(
        &mut tx,
        &reference,
        &ats_core::privacy::export::Caller {
            audience: &ExportAudience::Staff(principal.clone()),
            actor: Actor::User(peer),
            trace_id: None,
        },
        ats_core::privacy::export::ExportFor::NewRequest,
        &context,
    )
    .await
    .unwrap();
    let section = &staff["recorded_interviews"][0]["synthesis"];
    assert_eq!(section["status"], "completed");
    assert!(section.get("items").is_none());
    assert!(!staff.to_string().contains("StaffExportCanary"));
    assert!(!staff.to_string().contains("suggested_rating"));
    assert!(!staff.to_string().contains("citations"));
    let evaluations = staff["ai_evaluations"].as_array().unwrap();
    assert_eq!(evaluations.len(), 2);
    for evaluation in evaluations {
        assert_eq!(evaluation["feature"], synthesis::PURPOSE);
        assert!(evaluation.get("outcome").is_none());
    }
    tx.commit().await.unwrap();
    let restricted =
        testing::insert_user(&pool, org, "restricted@example.test", OrgRole::Member, None).await;
    let token = testing::insert_session(&pool, org, restricted, now).await;
    let restricted = sessions::resolve(&pool, &token, now)
        .await
        .unwrap()
        .unwrap()
        .1
        .unwrap();
    let audience = ExportAudience::Staff(restricted.clone());
    let mut tx = testing::tenant_tx(&pool, org).await;
    let provider = registry::PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"interviews"))
        .unwrap();
    let section = provider
        .export(&mut tx, &reference, &audience, &Default::default())
        .await
        .unwrap();
    assert_eq!(
        section["recorded_interviews"][0]["synthesis"]["status"],
        "completed"
    );
    assert!(
        section["recorded_interviews"][0]["synthesis"]
            .get("items")
            .is_none()
    );
    assert!(matches!(
        testing::export_document(
            &mut tx,
            &reference,
            &ats_core::privacy::export::Caller {
                audience: &audience,
                actor: Actor::User(restricted.user_id()),
                trace_id: None,
            },
            ats_core::privacy::export::ExportFor::NewRequest,
            &context
        )
        .await,
        Err(ats_core::privacy::export::ExportError::Forbidden)
    ));
    tx.commit().await.unwrap();
    let (_, token) = testing::insert_portal_session(
        &pool,
        org,
        access.unit,
        candidate,
        "person@example.test",
        now,
    )
    .await;
    let portal = ats_core::portal::sessions::authenticate(&pool, &keys, &token, clock.as_ref())
        .await
        .unwrap()
        .unwrap();
    let mut tx = portal
        .begin(&pool, ats_core::portal::PortalAccess::Write, clock.as_ref())
        .await
        .unwrap()
        .unwrap();
    let own = testing::export_document(
        &mut tx,
        &reference,
        &ats_core::privacy::export::Caller {
            audience: &ExportAudience::Candidate(portal),
            actor: Actor::Candidate(candidate),
            trace_id: None,
        },
        ats_core::privacy::export::ExportFor::NewRequest,
        &context,
    )
    .await
    .unwrap();
    for evaluation in own["ai_evaluations"].as_array().unwrap() {
        let item = &evaluation["outcome"]["items"][0];
        assert_eq!(item["suggested_rating"], "yes");
        assert_eq!(item["evidence"][0]["citations"][0]["segment_id"], 1);
    }
    assert_eq!(
        own["recorded_interviews"][0]["synthesis"]["items"][0]["evidence"][0]["statement"],
        "StaffExportCanary"
    );
    tx.commit().await.unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    submission::submit(
        &mut tx,
        access.unit,
        &principal,
        Submission {
            application: upload.application,
            stage: upload.stage,
            ratings: vec![Rating {
                attribute_id: draft.template[0].id,
                rating: Some(Recommendation::Yes),
                note: None,
            }],
            recommendation: Recommendation::Yes,
            notes: None,
            trace_id: None,
            at: now,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    assert_eq!(
        synthesis::read(&mut tx, reader, id)
            .await
            .unwrap()
            .unwrap()
            .id,
        replacement
    );
    let changed = [
        ("Alex", SpeakerRole::Interviewer),
        ("Lee", SpeakerRole::Candidate),
    ];
    transcripts::set_roles(&mut tx, access, id, &changed, &|| now)
        .await
        .unwrap();
    let fresh = synthesis::read(&mut tx, access, id).await.unwrap().unwrap();
    assert_ne!(fresh.id, replacement);
    assert!(matches!(fresh.status, synthesis::SynthesisStatus::Pending));
    assert!(fresh.items.is_none());
    tx.commit().await.unwrap();
    let task = testing::system_scalar(&pool, "SELECT input::text FROM underway.task WHERE task_queue_name = 'interviews.synthesize' ORDER BY created_at DESC LIMIT 1").await.unwrap();
    assert!(task.contains(&fresh.id.to_string()));
    synthesis::run(
        &pool,
        &gateway,
        clock.as_ref(),
        synthesis::Input {
            organization_id: org.as_uuid(),
            business_unit_id: access.unit.as_uuid(),
            interview_id: id.as_uuid(),
            synthesis_id: fresh.id,
        },
    )
    .await
    .unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    let corrected = synthesis::read(&mut tx, access, id).await.unwrap().unwrap();
    assert_eq!(corrected.dropped_items, 1);
    assert!(corrected.items.unwrap()[0].evidence.is_empty());
    tx.commit().await.unwrap();
}
