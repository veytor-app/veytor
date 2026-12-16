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
async fn providers_clear_personal_data_and_keep_the_counted_records() {
    use std::sync::Arc;

    use ats_core::ai::{FakeProvider, ManualClock};
    use ats_core::auth::OrgRole;
    use ats_core::country_packs::Purpose;
    use ats_core::portal::sessions;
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
        },
    )
    .await
    .unwrap();
    repo::candidates::get_for_update(&mut tx, unit, id)
        .await
        .unwrap()
        .unwrap();
    for provider in PROVIDERS {
        assert!(
            provider
                .erase(&mut tx, &reference)
                .await
                .unwrap()
                .is_empty()
        );
    }
    tx.commit().await.unwrap();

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
        repo::ai_audit::for_candidate(&mut tx, unit, id)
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
