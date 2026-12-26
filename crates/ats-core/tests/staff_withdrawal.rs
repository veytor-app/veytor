//! A staff-recorded consent withdrawal (consent spec §7.11): it writes a `withdrawn` row with
//! `source: staff_recorded` and no evidence, and the guard refuses the purpose at once.

use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::privacy::audit::ReceivedVia;
use ats_core::privacy::consents::{ConsentAction, ConsentSource, ConsentStatus, withdraw_recorded};
use ats_core::privacy::guard::{ConsentError, require_active_consent};
use ats_core::repo;
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;

fn now() -> Timestamp {
    "2026-12-07T09:00:00Z".parse().unwrap()
}

#[tokio::test]
async fn a_staff_withdrawal_writes_staff_recorded_and_the_guard_refuses_at_once() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let user = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    let candidate =
        testing::insert_candidate(&pool, org, unit, user, "Ana Souza", "ana@acme.test", now())
            .await;
    append_consent(
        &pool,
        org,
        unit,
        candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        999,
        None,
        now(),
    )
    .await;

    let mut tx = testing::tenant_tx(&pool, org).await;
    repo::candidates::get_for_update(&mut tx, unit, candidate)
        .await
        .unwrap()
        .expect("the candidate");
    require_active_consent(&mut tx, unit, candidate, Purpose::AiScoring, now())
        .await
        .expect("the seeded grant is active");

    let state = withdraw_recorded(
        &mut tx,
        unit,
        candidate,
        Purpose::AiScoring,
        user,
        ReceivedVia::InPerson,
        jiff::civil::Date::constant(2026, 12, 7),
        now(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(state.status, ConsentStatus::Withdrawn);
    // The guard reads the latest row, so it refuses in the same transaction.
    assert!(matches!(
        require_active_consent(&mut tx, unit, candidate, Purpose::AiScoring, now()).await,
        Err(ConsentError::NoActiveConsent {
            purpose: Purpose::AiScoring
        })
    ));
    // Idempotent: a second withdrawal of the inactive purpose writes nothing.
    let again = withdraw_recorded(
        &mut tx,
        unit,
        candidate,
        Purpose::AiScoring,
        user,
        ReceivedVia::Letter,
        jiff::civil::Date::constant(2026, 12, 7),
        now(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(again.status, ConsentStatus::Withdrawn);
    tx.commit().await.unwrap();

    let latest: String = testing::system_scalar(
        &pool,
        &format!(
            "SELECT source FROM privacy_consents WHERE candidate_id = '{candidate}'
             ORDER BY occurred_at DESC LIMIT 1"
        ),
    )
    .await
    .expect("a row");
    assert_eq!(latest, ConsentSource::StaffRecorded.as_str());
    let rows: String = testing::system_scalar(
        &pool,
        &format!("SELECT count(*)::text FROM privacy_consents WHERE candidate_id = '{candidate}'"),
    )
    .await
    .unwrap();
    assert_eq!(rows, "2", "the grant and one withdrawal");
    let evidence: Option<String> = testing::system_scalar(
        &pool,
        &format!(
            "SELECT evidence_message_id FROM privacy_consents
             WHERE candidate_id = '{candidate}' AND action = 'withdrawn'"
        ),
    )
    .await;
    assert!(evidence.is_none());
    let traced: Option<String> = testing::system_scalar(
        &pool,
        &format!(
            "SELECT details->>'received_via' FROM audit_logs
             WHERE action = 'consent.withdrawn' AND subject->>'id' = '{candidate}'"
        ),
    )
    .await;
    assert_eq!(traced.as_deref(), Some("in_person"));
}
