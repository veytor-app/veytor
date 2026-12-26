//! Schema coverage of the candidate data registry (ADR 0004 §7).

use std::collections::BTreeSet;

use ats_core::db;
use ats_core::privacy::registry::PROVIDERS;
use ats_core::testing::TestDatabase;

#[tokio::test]
async fn every_table_with_candidate_data_is_claimed_by_one_provider() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();

    let mut claimed = BTreeSet::new();
    for table in PROVIDERS.iter().flat_map(|provider| provider.tables()) {
        assert!(claimed.insert(*table), "{table} has two providers");
    }
    let candidate_tables: Vec<String> = sqlx::query_scalar(
        "SELECT relation.relname::text
         FROM pg_class relation
         JOIN pg_namespace namespace ON namespace.oid = relation.relnamespace
         JOIN pg_attribute column_info ON column_info.attrelid = relation.oid
         WHERE namespace.nspname = 'public' AND relation.relkind IN ('r', 'p')
           AND column_info.attname = 'candidate_id' AND NOT column_info.attisdropped
         ORDER BY relation.relname",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    // The ledger has no PII and remains as proof that past processing was lawful.
    let missing: Vec<_> = candidate_tables
        .iter()
        .filter(|table| table.as_str() != "privacy_consents" && !claimed.contains(table.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "tables without a candidate data provider: {missing:?}"
    );
}

#[tokio::test]
async fn applications_export_includes_only_the_candidates_stage_history_and_survives_erasure() {
    use ats_core::ids::UserId;
    use ats_core::privacy::registry::{self, CandidateRef};
    use ats_core::privacy::{ExportAudience, audit::Actor};
    use ats_core::testing::{self, pipeline::insert_application};
    use serde_json::json;

    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "application-export").await;
    let (other_org, other_org_unit) =
        testing::create_organization(&pool, "other-application-export").await;
    let other_unit = testing::create_business_unit(&pool, org, "Other unit").await;
    let actor = UserId::new();
    let at = "2026-01-01T09:00:00Z".parse().unwrap();

    let mut applications = Vec::new();
    for (organization, business_unit, email) in [
        (org, unit, "candidate@example.test"),
        (org, unit, "other-candidate@example.test"),
        (org, other_unit, "other-unit@example.test"),
        (other_org, other_org_unit, "other-organization@example.test"),
    ] {
        let candidate = testing::insert_candidate(
            &pool,
            organization,
            business_unit,
            actor,
            "Example Candidate",
            email,
            at,
        )
        .await;
        applications.push(
            insert_application(&pool, organization, business_unit, candidate, actor, at).await,
        );
    }
    let application = &applications[0];
    let reference = CandidateRef {
        business_unit_id: unit,
        candidate_id: application.candidate_id,
        at,
    };
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE pipeline_stages SET name = 'Onsite interview', archived_at = now()
                 WHERE organization_id = $1 AND business_unit_id = $2 AND id = $3",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(application.interview_stage_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO stage_transitions
            (id, organization_id, business_unit_id, job_id, application_id,
             from_stage_id, to_stage_id, moved_by, moved_at)
         VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6,
                 jsonb_build_object('kind', 'user', 'id', $7::uuid),
                 TIMESTAMPTZ '2026-01-02 15:30:00+00')",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(application.job_id)
    .bind(application.application_id)
    .bind(application.applied_stage_id)
    .bind(application.interview_stage_id)
    .bind(actor.as_uuid())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let (_, token) = testing::insert_portal_session(
        &pool,
        org,
        unit,
        reference.candidate_id,
        "registry@example.test",
        at,
    )
    .await;
    let clock = ats_core::ai::ManualClock::new(at);
    let principal =
        ats_core::portal::sessions::authenticate(&pool, &testing::digest_keys(), &token, &clock)
            .await
            .unwrap()
            .unwrap();
    let mut tx = principal
        .begin(&pool, ats_core::portal::PortalAccess::Write, &clock)
        .await
        .unwrap()
        .unwrap();
    let audience = ExportAudience::Candidate(principal);
    let exported = testing::export_document(
        &mut tx,
        &reference,
        &ats_core::privacy::export::Caller {
            audience: &audience,
            actor: Actor::Candidate(reference.candidate_id),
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
    tx.commit().await.unwrap();
    assert_eq!(
        exported["applications"],
        json!([{
            "job_title": "Example job",
            "stage_history": [
                { "from_stage": null, "to_stage": "Applied", "moved_at": "2026-01-01T09:00:00Z" },
                { "from_stage": "Applied", "to_stage": "Onsite interview", "moved_at": "2026-01-02T15:30:00Z" }
            ]
        }])
    );

    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"applications"))
        .unwrap();
    assert!(provider.tables().contains(&"stage_transitions"));
    assert!(provider.tables().contains(&"stage_automation_runs"));
    for (organization, candidate_ref) in [
        (other_org, reference),
        (
            org,
            CandidateRef {
                business_unit_id: other_unit,
                ..reference
            },
        ),
    ] {
        let mut tx = testing::tenant_tx(&pool, organization).await;
        let section = provider
            .export(&mut tx, &candidate_ref, &audience, &Default::default())
            .await
            .unwrap();
        assert_eq!(section["applications"], json!([]));
    }

    // Default stages are named in the candidate's language; a stage someone named keeps its name.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let updated = sqlx::query("UPDATE candidates SET locale = 'pt-BR' WHERE id = $1")
        .bind(reference.candidate_id.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(updated.rows_affected(), 1);
    tx.commit().await.unwrap();
    let mut tx = testing::tenant_tx(&pool, org).await;
    let section = provider
        .export(&mut tx, &reference, &audience, &Default::default())
        .await
        .unwrap();
    drop(tx);
    let history = &section["applications"][0]["stage_history"];
    assert_eq!(history[0]["from_stage"], json!(null));
    let bundle: serde_json::Value =
        serde_json::from_str(include_str!("../../../frontend/src/locales/pt-BR.json")).unwrap();
    let applied = &bundle["pipeline"]["stages"]["applied"];
    assert_eq!(&history[0]["to_stage"], applied);
    assert_eq!(&history[1]["from_stage"], applied);
    assert_eq!(history[1]["to_stage"], "Onsite interview");

    let before_applications = testing::snapshot(&pool, "applications").await;
    let before_transitions = testing::snapshot(&pool, "stage_transitions").await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    ats_core::repo::candidates::get_for_update(&mut tx, unit, reference.candidate_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        provider
            .erase(&mut tx, &reference, &Default::default())
            .await
            .unwrap()
            .is_empty()
    );
    tx.commit().await.unwrap();
    assert_eq!(
        testing::snapshot(&pool, "applications").await,
        before_applications
    );
    assert_eq!(
        testing::snapshot(&pool, "stage_transitions").await,
        before_transitions
    );
}

#[tokio::test]
async fn providers_clear_personal_data_and_keep_the_counted_records() {
    use std::sync::Arc;

    use ats_core::ai::{FakeProvider, ManualClock};
    use ats_core::auth::OrgRole;
    use ats_core::country_packs::Purpose;
    use ats_core::portal::{email_intents, sessions};
    use ats_core::privacy::audit::Actor;
    use ats_core::privacy::consents::ConsentAction;
    use ats_core::privacy::registry::CandidateRef;
    use ats_core::privacy::requests::{
        PrivacyRequest, RequestKind, RequestStatus, RequestedBy, Resolution,
    };
    use ats_core::repo;
    use ats_core::testing;
    use ats_core::testing::ai_feature::{self, ScoreOutcome, ScoringFeature, append_consent};
    use serde_json::json;
    use uuid::Uuid;

    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let at = "2026-12-01T10:00:00Z".parse().unwrap();
    let (org, unit) = testing::create_organization(&pool, "registry").await;
    let owner = testing::insert_user(&pool, org, "owner@example.com", OrgRole::Owner, None).await;
    let id = testing::insert_candidate(&pool, org, unit, owner, "Ana", "ana@example.com", at).await;
    let reference = CandidateRef {
        business_unit_id: unit,
        candidate_id: id,
        at,
    };
    let (_, session) =
        testing::insert_portal_session(&pool, org, unit, id, "sign-in@ats.veytor.test", at).await;
    append_consent(
        &pool,
        org,
        unit,
        id,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        at,
    )
    .await;
    let clock = Arc::new(ManualClock::new(at));
    let fake = Arc::new(FakeProvider::new());
    fake.respond_for(
        ai_feature::LLM_PURPOSE,
        json!({ "score": 75, "citations": ["Name: Ana"] }),
    );
    let scorer = ScoringFeature::new(
        pool.clone(),
        ai_feature::fake_gateway(fake, clock.clone()),
        clock,
    );
    let ScoreOutcome::Stored(entry) = scorer.score(org, unit, id, Actor::System).await.unwrap()
    else {
        panic!("the evaluation was not stored");
    };
    let mut tx = testing::tenant_tx(&pool, org).await;
    let request_id = Uuid::new_v4();
    repo::privacy_requests::insert(
        &mut tx,
        &PrivacyRequest {
            id: request_id,
            business_unit_id: unit,
            candidate_id: id,
            kind: RequestKind::HumanReview,
            status: RequestStatus::Completed,
            ai_audit_entry_id: Some(entry),
            message: Some("Personal question".to_owned()),
            resolution: Some(Resolution::Confirmed),
            response: Some("Personal response".to_owned()),
            resolved_by: Some(owner),
            requested_by: RequestedBy::Candidate,
            due_at: at,
            execute_after: None,
            created_at: at,
            completed_at: Some(at),
            intake: ats_core::privacy::requests::Intake::default(),
            completeness: None,
        },
    )
    .await
    .unwrap();
    repo::candidates::get_for_update(&mut tx, unit, id)
        .await
        .unwrap()
        .unwrap();
    email_intents::expect_confirmation(&mut tx, request_id, unit, id, at)
        .await
        .unwrap();
    for provider in PROVIDERS {
        assert!(
            provider
                .erase(&mut tx, &reference, &Default::default())
                .await
                .unwrap()
                .is_empty()
        );
    }
    tx.commit().await.unwrap();
    assert!(
        testing::snapshot(&pool, "portal_email_intents")
            .await
            .is_empty()
    );

    let mut tx = testing::tenant_tx(&pool, org).await;
    let candidate = repo::candidates::get(&mut tx, unit, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(candidate.anonymized_at, Some(at));
    assert!(
        candidate.full_name.is_none() && candidate.email.is_none() && candidate.phone.is_none()
    );
    let request = repo::privacy_requests::find(&mut tx, unit, request_id, Some(id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request.status, RequestStatus::Completed);
    assert_eq!(request.ai_audit_entry_id, Some(entry));
    assert!(request.message.is_none() && request.response.is_none());
    assert_eq!(
        repo::ai_audit::for_candidate(&mut tx, unit, id, None, 100)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        repo::privacy_consents::latest(&mut tx, unit, id, Purpose::AiScoring)
            .await
            .unwrap()
            .is_some()
    );
    tx.commit().await.unwrap();
    assert!(
        testing::snapshot(&pool, "ai_audit_payloads")
            .await
            .is_empty()
    );
    assert!(testing::snapshot(&pool, "portal_sessions").await.is_empty());
    assert!(
        sessions::authenticate(
            &pool,
            &ats_core::testing::digest_keys(),
            &session,
            &ManualClock::new(at)
        )
        .await
        .unwrap()
        .is_none()
    );
}
