//! Blind-scorecard lifecycle against the live pipeline storage.

use ats_core::ai::ManualClock;
use ats_core::auth::{OrgRole, permissions::BusinessUnitRole, sessions};
use ats_core::db;
use ats_core::ids::{ApplicationId, JobId, PipelineStageId};
use ats_core::jobs::drafts::AttributeInput;
use ats_core::portal;
use ats_core::privacy::registry::{self, CandidateRef, PROVIDERS};
use ats_core::privacy::{ExportAudience, audit::Actor};
use ats_core::repo::candidates::CreatedBy;
use ats_core::scorecards::{
    PanelChange, Rating, Recommendation, ScorecardError, Submission, panel, submission, templates,
    view,
};
use ats_core::testing::{self, TestDatabase};
use serde_json::Value;
use uuid::Uuid;

#[tokio::test]
async fn panelist_cannot_read_peer_content_until_own_final_submission() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "blind-panel").await;
    let owner = testing::insert_user(&pool, org, "owner@example.test", OrgRole::Owner, None).await;
    let first = testing::insert_user(&pool, org, "first@example.test", OrgRole::Member, None).await;
    let second =
        testing::insert_user(&pool, org, "second@example.test", OrgRole::Admin, None).await;
    let late = testing::insert_user(&pool, org, "late@example.test", OrgRole::Member, None).await;
    testing::insert_membership(&pool, org, first, unit, BusinessUnitRole::Interviewer).await;
    testing::insert_membership(&pool, org, late, unit, BusinessUnitRole::HiringManager).await;
    let at = "2026-01-01T00:00:00Z".parse().unwrap();
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        owner,
        "Candidate",
        "candidate@example.test",
        at,
    )
    .await;
    let fixture =
        testing::pipeline::insert_application(&pool, org, unit, candidate, owner, at).await;
    let application = ApplicationId::from_uuid(fixture.application_id);
    let job = JobId::from_uuid(fixture.job_id);
    let stage = PipelineStageId::from_uuid(fixture.interview_stage_id);
    let attribute = Uuid::new_v4();
    let mut tx = testing::tenant_tx(&pool, org).await;
    templates::put(
        &mut tx,
        unit,
        job,
        stage,
        vec![AttributeInput {
            id: Some(attribute),
            name: "Communication".into(),
            description: String::new(),
            criterion_id: None,
        }],
        at,
    )
    .await
    .unwrap();
    panel::set(
        &mut tx,
        unit,
        PanelChange {
            application,
            stage,
            user_ids: vec![first, second],
            requested_by: CreatedBy::User(owner),
            at,
            trace_id: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let mut staff = Vec::new();
    for user in [first, second, owner] {
        let token = testing::insert_session(&pool, org, user, at).await;
        staff.push(
            sessions::resolve(&pool, &token, at)
                .await
                .unwrap()
                .unwrap()
                .1
                .unwrap(),
        );
    }

    let input = |note: &str| Submission {
        application,
        stage,
        ratings: vec![Rating {
            attribute_id: attribute,
            rating: Some(Recommendation::Yes),
            note: Some(note.into()),
        }],
        recommendation: Recommendation::StrongYes,
        notes: Some(note.into()),
        trace_id: None,
        at,
    };
    let mut tx = testing::tenant_tx(&pool, org).await;
    submission::submit(&mut tx, unit, &staff[0], input("peer-canary"))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = testing::tenant_tx(&pool, org).await;
    let locked =
        serde_json::to_value(view(&mut tx, unit, &staff[1], application).await.unwrap()).unwrap();
    let stage_value = &locked["stages"][0];
    assert_eq!(stage_value["locked"], true);
    assert_eq!(stage_value["submissions"], Value::Array(vec![]));
    assert!(!locked.to_string().contains("peer-canary"));
    assert!(!locked.to_string().contains("strong_yes"));
    let manager =
        serde_json::to_value(view(&mut tx, unit, &staff[2], application).await.unwrap()).unwrap();
    assert!(manager.to_string().contains("peer-canary"));
    tx.commit().await.unwrap();

    let reference = CandidateRef {
        business_unit_id: unit,
        candidate_id: candidate,
        at,
    };
    let mut tx = testing::tenant_tx(&pool, org).await;
    let staff_export = testing::export_document(
        &mut tx,
        &reference,
        &ats_core::privacy::export::Caller {
            audience: &ExportAudience::Staff(staff[1].clone()),
            actor: Actor::User(second),
            trace_id: None,
        },
        ats_core::privacy::export::ExportFor::NewRequest,
        &registry::ExportContext {
            keys: &ats_core::testing::digest_keys(),
            store: None,
            clock: &ManualClock::new(at),
            white_label_rpo: false,
            share_grant: None,
        },
    )
    .await
    .unwrap();
    assert!(!staff_export.to_string().contains("peer-canary"));
    assert_eq!(
        staff_export["scorecards"]["omitted_stages"][0]["reason"],
        "blind_review_pending"
    );
    tx.commit().await.unwrap();

    let (_, token) =
        testing::insert_portal_session(&pool, org, unit, candidate, "scorecard@example.test", at)
            .await;
    let clock = ManualClock::new(at);
    let principal = portal::sessions::authenticate(&pool, &testing::digest_keys(), &token, &clock)
        .await
        .unwrap()
        .unwrap();
    let reader = principal.clone();
    let mut tx = principal
        .begin(&pool, portal::PortalAccess::Write, &clock)
        .await
        .unwrap()
        .unwrap();
    let candidate_export = testing::export_document(
        &mut tx,
        &reference,
        &ats_core::privacy::export::Caller {
            audience: &ExportAudience::Candidate(principal),
            actor: Actor::Candidate(candidate),
            trace_id: None,
        },
        ats_core::privacy::export::ExportFor::NewRequest,
        &registry::ExportContext {
            keys: &ats_core::testing::digest_keys(),
            store: None,
            clock: &clock,
            white_label_rpo: false,
            share_grant: None,
        },
    )
    .await
    .unwrap();
    let serialized = candidate_export["scorecards"].to_string();
    assert!(serialized.contains("peer-canary"));
    assert!(!serialized.contains(&first.to_string()));
    assert!(!serialized.contains("interviewer"));
    tx.commit().await.unwrap();

    // A default stage is named in the candidate's language; a stage someone named keeps its name.
    let exported_stage = async || {
        let mut tx = testing::tenant_tx(&pool, org).await;
        let audience = ExportAudience::Candidate(reader.clone());
        let section = PROVIDERS
            .iter()
            .find(|provider| provider.tables().contains(&"scorecard_submissions"))
            .unwrap()
            .export(&mut tx, &reference, &audience, &Default::default())
            .await
            .unwrap();
        section["scorecards"]["submissions"][0]["stage"].clone()
    };
    let change = async |statement: &'static str, id: Uuid| {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        let changed = sqlx::query(statement)
            .bind(org.as_uuid())
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(changed.rows_affected(), 1);
        tx.commit().await.unwrap();
    };
    let label = |bundle: &str| {
        serde_json::from_str::<Value>(bundle).unwrap()["pipeline"]["stages"]["interview"].clone()
    };
    assert_eq!(
        exported_stage().await,
        label(include_str!("../../../frontend/src/locales/en-US.json"))
    );
    change(
        "UPDATE candidates SET locale = 'pt-BR' WHERE organization_id = $1 AND id = $2",
        candidate.as_uuid(),
    )
    .await;
    assert_eq!(
        exported_stage().await,
        label(include_str!("../../../frontend/src/locales/pt-BR.json"))
    );
    change(
        "UPDATE pipeline_stages SET name = 'Onsite interview'
         WHERE organization_id = $1 AND id = $2",
        fixture.interview_stage_id,
    )
    .await;
    assert_eq!(exported_stage().await, "Onsite interview");

    let mut tx = testing::tenant_tx(&pool, org).await;
    assert!(matches!(
        panel::set(
            &mut tx,
            unit,
            PanelChange {
                application,
                stage,
                user_ids: vec![first, second, late],
                requested_by: CreatedBy::User(owner),
                at,
                trace_id: None,
            }
        )
        .await,
        Err(ScorecardError::Conflict("panel.already_readable")),
    ));
    drop(tx);

    let mut tx = testing::tenant_tx(&pool, org).await;
    let unlocked = serde_json::to_value(
        submission::submit(&mut tx, unit, &staff[1], input("own-canary"))
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(unlocked.to_string().contains("peer-canary"));
    assert!(unlocked.to_string().contains("own-canary"));
    assert_eq!(unlocked["stages"][0]["locked"], false);
    tx.commit().await.unwrap();

    let mut tx = testing::tenant_tx(&pool, org).await;
    assert!(matches!(
        submission::submit(&mut tx, unit, &staff[1], input("repeat")).await,
        Err(ScorecardError::AlreadySubmitted)
    ));
    drop(tx);

    let mut tx = testing::tenant_tx(&pool, org).await;
    let panel = panel::set(
        &mut tx,
        unit,
        PanelChange {
            application,
            stage,
            user_ids: vec![],
            requested_by: CreatedBy::User(owner),
            at,
            trace_id: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(panel.len(), 2, "submitted panelists are retained");
    let card = ats_core::repo::applications::get_card(&mut tx, unit, application.as_uuid())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (card.scorecards_requested, card.scorecards_submitted),
        (0, 2)
    );
    tx.commit().await.unwrap();

    let mut tx = testing::tenant_tx(&pool, org).await;
    let unlocked_export = testing::export_document(
        &mut tx,
        &reference,
        &ats_core::privacy::export::Caller {
            audience: &ExportAudience::Staff(staff[1].clone()),
            actor: Actor::User(second),
            trace_id: None,
        },
        ats_core::privacy::export::ExportFor::NewRequest,
        &registry::ExportContext {
            keys: &ats_core::testing::digest_keys(),
            store: None,
            clock: &ManualClock::new(at),
            white_label_rpo: false,
            share_grant: None,
        },
    )
    .await
    .unwrap();
    assert!(
        unlocked_export["scorecards"]
            .to_string()
            .contains("peer-canary")
    );
    tx.commit().await.unwrap();

    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"scorecard_submissions"))
        .unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    ats_core::repo::candidates::get_for_update(&mut tx, unit, candidate)
        .await
        .unwrap()
        .unwrap();
    provider
        .erase(&mut tx, &reference, &Default::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    let erased =
        serde_json::to_value(view(&mut tx, unit, &staff[2], application).await.unwrap()).unwrap();
    assert!(!erased.to_string().contains("peer-canary"));
    assert!(!erased.to_string().contains("own-canary"));
    assert!(erased.to_string().contains("strong_yes"));
    assert_eq!(
        erased["stages"][0]["submissions"].as_array().unwrap().len(),
        2
    );
}
