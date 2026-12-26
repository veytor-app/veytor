//! Right-to-erasure from the portal and by staff, unit retention settings, and the AI audit
//! chain after erasure (consent and privacy spec §5.2, §7.6, §7.7; ATS-002 S7 AC 1, 7, 8).

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{Clock, FakeProvider};
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::country_packs::Purpose;
use ats_core::ids::CandidateId;
use ats_core::privacy::audit::Actor;
use ats_core::privacy::consents::ConsentAction;
use ats_core::repo;
use ats_core::testing;
use ats_core::testing::ai_feature::{self, ScoreOutcome, ScoringFeature, append_consent};
use common::portal::{correct_email_during, create_candidate, portal_call};
use common::team::{Org, assert_problem, error_codes, org};
use common::{AuthApp, call};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

async fn candidate(app: &AuthApp, org: &Org, body: Value) -> CandidateId {
    let created = create_candidate(app, &org.owner_token, org.unit, body).await;
    assert_eq!(created.status, 201, "{}", created.text);
    CandidateId::from_uuid(serde_json::from_value(created.json()["id"].clone()).unwrap())
}

async fn portal_session(app: &AuthApp, org: &Org, id: CandidateId) -> String {
    let (_, token) = common::portal::insert_portal_session(
        &app.pool,
        org.id,
        org.unit,
        id,
        "erasure-session@ats.veytor.test",
        app.clock.now(),
    )
    .await;
    token.cookie_value().to_owned()
}

async fn staff_erase(
    app: &AuthApp,
    token: &str,
    org: &Org,
    id: CandidateId,
    confirm: bool,
) -> common::TestResponse {
    call(
        &app.router,
        "POST",
        &format!("/v1/business-units/{}/candidates/{id}/erasure", org.unit),
        token,
        Some(json!({ "confirm": confirm })),
    )
    .await
}

async fn get_candidate(app: &AuthApp, org: &Org, id: CandidateId) -> Value {
    let response = call(
        &app.router,
        "GET",
        &format!("/v1/business-units/{}/candidates/{id}", org.unit),
        &org.owner_token,
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    response.json()
}

async fn audit_actions(app: &AuthApp, org: &Org, action: &str) -> Vec<Value> {
    let response = call(
        &app.router,
        "GET",
        &format!("/v1/audit-logs?action={action}"),
        &org.owner_token,
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    response.json()["items"].as_array().unwrap().clone()
}

/// Both erasure entry points order a phone removal against other holders' writes.
#[tokio::test]
async fn erasures_take_the_number_lock_with_a_repeatable_read_role_default() {
    let app = AuthApp::with_repeatable_read(None).await;
    common::assert_candidate_write_isolation(&app.pool).await;
    let org = org(&app, "erase-phone").await;
    for (portal, phone) in [(false, "+5511988887777"), (true, "+5511988887778")] {
        let email = format!("erase-{portal}@example.com");
        let id = candidate(
            &app,
            &org,
            json!({ "full_name": "Phone Holder", "email": email, "phone": phone }),
        )
        .await;
        let token = portal_session(&app, &org, id).await;
        let mut held = testing::tenant_tx(&app.pool, org.id).await;
        repo::number_locks::lock(&mut held, &testing::digest_keys(), [phone])
            .await
            .unwrap();
        let pid = testing::backend_pid(&mut held).await;
        let mut erase = std::pin::pin!(async {
            if portal {
                portal_call(
                    &app.router,
                    "POST",
                    "/v1/portal/erasure",
                    &token,
                    Some(json!({ "confirm": true })),
                )
                .await
            } else {
                staff_erase(&app, &org.owner_token, &org, id, true).await
            }
        });
        tokio::select! {
            response = &mut erase => panic!("erasure bypassed the number lock: {}", response.text),
            () = testing::until_waiters_on(&app.pool, pid, 1) => {}
        }
        held.commit().await.unwrap();
        let response = erase.await;
        assert_eq!(response.status, 200, "{}", response.text);
        assert_eq!(response.json()["status"], "completed");
        assert!(get_candidate(&app, &org, id).await["phone"].is_null());
    }
}

/// AC 1: a portal erasure needs a session opened in the last 15 minutes; it erases at once
/// without a legal hold, ends the session, and returns a receipt that every later erasure, by the
/// candidate or by staff, returns again.
#[tokio::test]
async fn a_portal_erasure_needs_a_recent_sign_in_and_returns_one_receipt() {
    let app = AuthApp::new().await;
    let org = org(&app, "erase-portal").await;
    let id = candidate(
        &app,
        &org,
        json!({ "full_name": "Ana Erase", "email": "ana.erase@example.com", "phone": "+5511988887777" }),
    )
    .await;

    let stale = portal_session(&app, &org, id).await;
    app.clock.advance(Duration::from_secs(15 * 60 + 1));
    let refused = portal_call(
        &app.router,
        "POST",
        "/v1/portal/erasure",
        &stale,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_problem(&refused, 403, "recent-sign-in-required");
    assert!(get_candidate(&app, &org, id).await["anonymized_at"].is_null());

    let fresh = portal_session(&app, &org, id).await;
    let unconfirmed = portal_call(
        &app.router,
        "POST",
        "/v1/portal/erasure",
        &fresh,
        Some(json!({ "confirm": false })),
    )
    .await;
    assert_problem(&unconfirmed, 422, "validation-failed");
    assert_eq!(error_codes(&unconfirmed), ["confirm.required"]);

    // Exactly 15 minutes after sign-in is still recent.
    app.clock.advance(Duration::from_secs(15 * 60));
    let erased = portal_call(
        &app.router,
        "POST",
        "/v1/portal/erasure",
        &fresh,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    let receipt = erased.json();
    assert_eq!(receipt["status"], "completed");
    assert_eq!(receipt["erased_at"], app.clock.now().to_string());
    assert!(receipt.get("execute_after").is_none());

    // The session ended with the erasure; the record stays without personal data.
    let me = portal_call(&app.router, "GET", "/v1/portal/me", &fresh, None).await;
    assert_eq!(me.status, 401, "{}", me.text);
    let record = get_candidate(&app, &org, id).await;
    for field in ["full_name", "email", "phone", "country_code"] {
        assert!(record[field].is_null(), "{field}: {record}");
    }
    assert_eq!(record["anonymized_at"], receipt["erased_at"]);

    let again = staff_erase(&app, &org.owner_token, &org, id, true).await;
    assert_eq!(again.status, 200, "{}", again.text);
    assert_eq!(again.json(), receipt);
    let completed = audit_actions(&app, &org, "erasure.completed").await;
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0]["actor"]["kind"], "candidate");
    assert_eq!(completed[0]["details"]["request_id"], receipt["request_id"]);
    let register = call(
        &app.router,
        "GET",
        "/v1/privacy-requests?kind=erasure",
        &org.owner_token,
        None,
    )
    .await;
    assert_eq!(register.status, 200, "{}", register.text);
    let items = register.json()["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["id"], receipt["request_id"]);
    assert_eq!(items[0]["status"], "completed");
    assert_eq!(items[0]["requested_by"], "candidate");
}

#[tokio::test]
async fn a_correction_after_authentication_leaves_the_erasure_register_unchanged() {
    let app = AuthApp::new().await;
    let org = org(&app, "erase-corrected").await;
    for country in ["BR", "US"] {
        let id = candidate(
            &app,
            &org,
            json!({
                "full_name": "Ana Example",
                "email": format!("previous-{}@example.com", country.to_lowercase()),
                "country_code": country,
            }),
        )
        .await;
        let token = portal_session(&app, &org, id).await;
        let me = portal_call(&app.router, "GET", "/v1/portal/me", &token, None).await;
        assert_eq!(me.status, 200, "{}", me.text);
        let notice = &me.json()["notices"]["ai_scoring"];
        let granted = portal_call(
            &app.router,
            "PUT",
            "/v1/portal/consents/ai_scoring",
            &token,
            Some(json!({
                "action": "grant",
                "notice_version": notice["version"],
                "notice_sha256": notice["sha256"],
            })),
        )
        .await;
        assert_eq!(granted.status, 200, "{}", granted.text);
        let corrected = format!("corrected-{}@example.com", country.to_lowercase());
        let request = || {
            portal_call(
                &app.router,
                "POST",
                "/v1/portal/erasure",
                &token,
                Some(json!({ "confirm": true })),
            )
        };
        let rejected = correct_email_during(&app, &org, id, &corrected, request()).await;
        assert_problem(&rejected, 401, "unauthenticated");
        assert_problem(&request().await, 401, "unauthenticated");

        let record = get_candidate(&app, &org, id).await;
        assert_eq!(record["email"], corrected);
        assert_eq!(record["full_name"], "Ana Example");
        assert_eq!(record["consents"]["ai_scoring"]["status"], "active");
        assert!(record["anonymized_at"].is_null());
    }

    let register = call(
        &app.router,
        "GET",
        "/v1/privacy-requests?kind=erasure",
        &org.owner_token,
        None,
    )
    .await;
    assert_eq!(register.status, 200, "{}", register.text);
    assert_eq!(register.json()["items"], json!([]));
}

/// AC 1: staff erasure needs `privacy.manage`; under a legal hold (a US resident: one year after
/// the last activity) it is scheduled, and every consent is withdrawn at once.
#[tokio::test]
async fn a_staff_erasure_needs_privacy_manage_and_waits_for_a_legal_hold() {
    let app = AuthApp::new().await;
    let org = org(&app, "erase-staff").await;
    let id = candidate(
        &app,
        &org,
        json!({ "full_name": "Uma Hold", "email": "uma.hold@example.com", "country_code": "US" }),
    )
    .await;
    append_consent(
        &app.pool,
        org.id,
        org.unit,
        id,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        app.clock.now(),
    )
    .await;

    let recruiter = testing::insert_user(
        &app.pool,
        org.id,
        "recruiter@erase-staff.example",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        org.id,
        recruiter,
        org.unit,
        BusinessUnitRole::Recruiter,
    )
    .await;
    let recruiter_token = common::session_for(&app.pool, org.id, recruiter).await;
    assert_problem(
        &staff_erase(&app, &recruiter_token, &org, id, true).await,
        403,
        "forbidden",
    );
    assert_problem(
        &staff_erase(&app, &org.owner_token, &org, CandidateId::new(), true).await,
        404,
        "not-found",
    );
    let unconfirmed = staff_erase(&app, &org.owner_token, &org, id, false).await;
    assert_problem(&unconfirmed, 422, "validation-failed");

    let last_activity: Timestamp = get_candidate(&app, &org, id).await["last_activity_at"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let scheduled = staff_erase(&app, &org.owner_token, &org, id, true).await;
    assert_eq!(scheduled.status, 200, "{}", scheduled.text);
    let receipt = scheduled.json();
    assert_eq!(receipt["status"], "scheduled");
    assert!(receipt.get("erased_at").is_none());
    assert_eq!(
        receipt["execute_after"],
        (last_activity + SignedDuration::from_hours(365 * 24)).to_string()
    );
    let record = get_candidate(&app, &org, id).await;
    assert!(record["anonymized_at"].is_null());
    assert_eq!(record["consents"]["ai_scoring"]["status"], "withdrawn");
    assert_eq!(
        audit_actions(&app, &org, "erasure.scheduled").await.len(),
        1
    );
    let withdrawn = audit_actions(&app, &org, "consent.withdrawn").await;
    assert_eq!(withdrawn.len(), 1);
    assert_eq!(withdrawn[0]["actor"]["kind"], "user");
    assert!(withdrawn[0]["details"]["portal_session_id"].is_null());
    let again = staff_erase(&app, &org.owner_token, &org, id, true).await;
    assert_eq!(
        again.json(),
        receipt,
        "the same receipt until the hold ends"
    );

    // A candidate anonymized without an erasure request has no receipt to return.
    let other = candidate(
        &app,
        &org,
        json!({ "full_name": "Old Record", "email": "old@example.com" }),
    )
    .await;
    testing::anonymize_candidate(&app.pool, other, app.clock.now()).await;
    assert_problem(
        &staff_erase(&app, &org.owner_token, &org, other, true).await,
        410,
        "candidate-anonymized",
    );
}

async fn one_connection_pool(app: &AuthApp) -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(app.test_db.connect_options())
        .await
        .unwrap()
}

/// A process of the API that has one database connection and has served nothing yet.
async fn one_connection_router(app: &AuthApp) -> axum::Router {
    let state = ats_api::app::AppState::new(
        one_connection_pool(app).await,
        ats_core::testing::digest_keys(),
    )
    .with_clock(app.clock.clone())
    .with_auth(ats_api::app::AuthConfig {
        public_origin: Some(common::ORIGIN.to_owned()),
        sessions: ats_core::auth::SessionSettings::default(),
        trusted_proxies: Vec::new(),
    });
    ats_api::app::router(state, ats_api::app::LayerConfig::default())
}

/// A held erasure enqueues the purge inside the request's transaction, so the request needs no
/// second connection. Each request is the first of its process, when no producer exists yet.
#[tokio::test]
async fn a_held_erasure_needs_only_one_database_connection() {
    let app = AuthApp::new().await;
    let org = org(&app, "erase-one-connection").await;
    for (name, by_staff) in [("portal", false), ("staff", true)] {
        let id = candidate(
            &app,
            &org,
            json!({ "full_name": "One Line", "email": format!("{name}@example.com"), "country_code": "US" }),
        )
        .await;
        append_consent(
            &app.pool,
            org.id,
            org.unit,
            id,
            Purpose::AiScoring,
            ConsentAction::Granted,
            1,
            None,
            app.clock.now(),
        )
        .await;
        let session = portal_session(&app, &org, id).await;
        let router = one_connection_router(&app).await;

        let erased = if by_staff {
            let uri = format!("/v1/business-units/{}/candidates/{id}/erasure", org.unit);
            call(
                &router,
                "POST",
                &uri,
                &org.owner_token,
                Some(json!({ "confirm": true })),
            )
            .await
        } else {
            portal_call(
                &router,
                "POST",
                "/v1/portal/erasure",
                &session,
                Some(json!({ "confirm": true })),
            )
            .await
        };

        assert_eq!(erased.status, 200, "{name}: {}", erased.text);
        assert_eq!(erased.json()["status"], "scheduled", "{name}");
    }
}

/// A transaction that reads and writes every organization's rows.
async fn system_tx(app: &AuthApp) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

/// A candidate whose legal hold and retention ended, with a resume in the object store.
async fn expired_candidate_with_a_resume(app: &AuthApp, org: &Org, name: &str) -> CandidateId {
    let id = candidate(
        app,
        org,
        json!({ "full_name": "Old Line", "email": format!("{name}@example.com"), "country_code": "US" }),
    )
    .await;
    let document = uuid::Uuid::new_v4();
    let organization = org.id.as_uuid();
    let mut tx = system_tx(app).await;
    sqlx::query(&format!(
        "UPDATE candidates SET last_activity_at = '2000-01-01', retention_until = '2001-01-01'
         WHERE id = '{id}'"
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(&format!(
        "INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id,
             kind, object_key, content_kind, size_bytes, sha256, channel, review_status,
             created_at)
         VALUES ('{document}', '{organization}', '{}', '{id}', 'resume',
             'orgs/{organization}/resumes/{document}', 'pdf', 1, repeat('a', 64),
             'staff_upload', 'accepted', '2000-01-01')",
        org.unit
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

/// The queued object deletions, and the jobs that will run them.
async fn queued_deletions(app: &AuthApp) -> (i64, i64) {
    let mut tx = system_tx(app).await;
    let objects = sqlx::query_scalar("SELECT count(*) FROM object_deletions")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let jobs = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task WHERE task_queue_name = 'privacy.delete_objects'",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap();
    (objects, jobs)
}

/// An erasure that runs at once queues the stored objects and their job inside the request's
/// transaction, so it needs no second connection either.
#[tokio::test]
async fn an_erasure_of_a_stored_object_needs_only_one_database_connection() {
    let app = AuthApp::new().await;
    let org = org(&app, "erase-object-one-connection").await;
    for (name, by_staff, queued) in [("portal", false, 1), ("staff", true, 2)] {
        let id = expired_candidate_with_a_resume(&app, &org, name).await;
        let session = portal_session(&app, &org, id).await;
        let router = one_connection_router(&app).await;

        let erased = if by_staff {
            let uri = format!("/v1/business-units/{}/candidates/{id}/erasure", org.unit);
            let body = Some(json!({ "confirm": true }));
            call(&router, "POST", &uri, &org.owner_token, body).await
        } else {
            let body = Some(json!({ "confirm": true }));
            portal_call(&router, "POST", "/v1/portal/erasure", &session, body).await
        };

        assert_eq!(erased.status, 200, "{name}: {}", erased.text);
        assert_eq!(erased.json()["status"], "completed", "{name}");
        assert_eq!(queued_deletions(&app).await, (queued, queued), "{name}");
    }
}

#[tokio::test]
async fn the_retention_sweep_needs_only_one_database_connection() {
    let app = AuthApp::new().await;
    let org = org(&app, "sweep-one-connection").await;
    expired_candidate_with_a_resume(&app, &org, "sweep").await;
    let erasure = ats_core::privacy::erasure::Erasure::new(
        one_connection_pool(&app).await,
        testing::digest_keys(),
    );

    let report = ats_core::privacy::sweep::sweep_organization(&erasure, org.id, app.clock.now())
        .await
        .expect("sweep");

    assert_eq!(report.retention_anonymized, 1, "{report:?}");
    assert_eq!(report.skipped_candidates, 0, "{report:?}");
    assert_eq!(queued_deletions(&app).await, (1, 1));
}

/// Spec §7.6: under a legal hold no AI processing happens. While the candidate's erasure is
/// `scheduled`, the portal refuses a grant (`409 erasure-scheduled`), the consent guard refuses
/// even a grant that reached the ledger, and a withdrawal still works.
#[tokio::test]
async fn a_scheduled_erasure_refuses_new_consent_and_ai_processing() {
    let app = AuthApp::new().await;
    let org = org(&app, "erase-hold-consent").await;
    let id = candidate(
        &app,
        &org,
        json!({ "full_name": "Hal Hold", "email": "hal.hold@example.com", "country_code": "US" }),
    )
    .await;
    let session = portal_session(&app, &org, id).await;
    let me = portal_call(&app.router, "GET", "/v1/portal/me", &session, None).await;
    assert_eq!(me.status, 200, "{}", me.text);
    let notice = me.json()["notices"]["ai_scoring"].clone();
    let decide = |action: &'static str| {
        let session = session.clone();
        let notice = notice.clone();
        let router = app.router.clone();
        async move {
            portal_call(
                &router,
                "PUT",
                "/v1/portal/consents/ai_scoring",
                &session,
                Some(json!({
                    "action": action,
                    "notice_version": notice["version"],
                    "notice_sha256": notice["sha256"],
                })),
            )
            .await
        }
    };
    let granted = decide("grant").await;
    assert_eq!(granted.status, 200, "{}", granted.text);

    let erased = portal_call(
        &app.router,
        "POST",
        "/v1/portal/erasure",
        &session,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_eq!(erased.json()["status"], "scheduled");

    // The same session cannot grant again while the erasure waits for the hold.
    assert_problem(&decide("grant").await, 409, "erasure-scheduled");
    let record = get_candidate(&app, &org, id).await;
    assert_eq!(record["consents"]["ai_scoring"]["status"], "withdrawn");
    assert_eq!(audit_actions(&app, &org, "consent.granted").await.len(), 1);

    // A grant that reaches the ledger anyway gives the guard no consent: no AI call is made.
    append_consent(
        &app.pool,
        org.id,
        org.unit,
        id,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        app.clock.now(),
    )
    .await;
    let fake = Arc::new(FakeProvider::new());
    let feature = ScoringFeature::new(
        app.pool.clone(),
        ai_feature::fake_gateway(fake.clone(), app.clock.clone()),
        app.clock.clone(),
    );
    assert!(matches!(
        feature
            .score(org.id, org.unit, id, Actor::System)
            .await
            .unwrap(),
        ScoreOutcome::Skipped
    ));
    assert!(fake.requests().is_empty(), "no LLM call under a legal hold");

    // Withdrawing that grant still works.
    let withdrawn = decide("withdraw").await;
    assert_eq!(withdrawn.status, 200, "{}", withdrawn.text);
    assert_eq!(withdrawn.json()["status"], "withdrawn");
    assert_eq!(
        get_candidate(&app, &org, id).await["consents"]["ai_scoring"]["status"],
        "withdrawn"
    );
}

/// AC 7: `retention_days` stays inside the unit's bounds (`422` outside them), recomputes the
/// retention date of the unit's candidates within each one's effective bounds, and writes
/// `business_unit.retention_changed`.
#[tokio::test]
async fn retention_days_stay_inside_the_bounds_and_recompute_retention() {
    let app = AuthApp::new().await;
    let org = org(&app, "retention-days").await;
    let local = candidate(
        &app,
        &org,
        json!({ "full_name": "Bia Local", "email": "bia@example.com" }),
    )
    .await;
    let resident = candidate(
        &app,
        &org,
        json!({ "full_name": "Sam Resident", "email": "sam@example.com", "country_code": "US" }),
    )
    .await;
    let patch = |body: Value| {
        let app = &app;
        let org = &org;
        async move {
            call(
                &app.router,
                "PATCH",
                &format!("/v1/business-units/{}", org.unit),
                &org.owner_token,
                Some(body),
            )
            .await
        }
    };
    // The unit is in Brazil: 30 to 730 days.
    for days in [0, 29, 731] {
        let refused = patch(json!({ "retention_days": days })).await;
        assert_problem(&refused, 422, "validation-failed");
        assert_eq!(
            error_codes(&refused),
            ["retention_days.out_of_range"],
            "{days}"
        );
    }
    let retention = |id: CandidateId| {
        let app = &app;
        let org = &org;
        async move {
            let record = get_candidate(app, org, id).await;
            let last: Timestamp = record["last_activity_at"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap();
            let until: Timestamp = record["retention_until"].as_str().unwrap().parse().unwrap();
            (until.as_second() - last.as_second()) / 86_400
        }
    };
    assert_eq!(
        (retention(local).await, retention(resident).await),
        (180, 365)
    );

    let changed = patch(json!({ "retention_days": 200 })).await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    assert_eq!(changed.json()["retention_days"], 200);
    // The US resident's effective minimum (and legal hold) is 365 days.
    assert_eq!(
        (retention(local).await, retention(resident).await),
        (200, 365)
    );
    let later = candidate(
        &app,
        &org,
        json!({ "full_name": "Lia Later", "email": "lia@example.com" }),
    )
    .await;
    assert_eq!(retention(later).await, 200);
    let rows = audit_actions(&app, &org, "business_unit.retention_changed").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["subject"],
        json!({ "kind": "business_unit", "id": org.unit })
    );
    assert_eq!(
        rows[0]["details"],
        json!({ "previous_days": null, "retention_days": 200, "candidates": 2 })
    );

    // Another field alone changes no retention and writes no row.
    assert_eq!(patch(json!({ "name": "Renamed Unit" })).await.status, 200);
    assert_eq!(
        audit_actions(&app, &org, "business_unit.retention_changed")
            .await
            .len(),
        1
    );
    let reset = patch(json!({ "retention_days": null })).await;
    assert_eq!(reset.status, 200, "{}", reset.text);
    assert!(reset.json()["retention_days"].is_null());
    assert_eq!((retention(local).await, retention(later).await), (180, 180));
    assert_eq!(
        audit_actions(&app, &org, "business_unit.retention_changed")
            .await
            .len(),
        2
    );
}

async fn score(app: &AuthApp, org: &Org, id: CandidateId) {
    append_consent(
        &app.pool,
        org.id,
        org.unit,
        id,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        app.clock.now(),
    )
    .await;
    let fake = Arc::new(FakeProvider::new());
    fake.respond_for(
        ai_feature::LLM_PURPOSE,
        json!({ "score": 80, "citations": ["Quote"] }),
    );
    let feature = ScoringFeature::new(
        app.pool.clone(),
        ai_feature::fake_gateway(fake, app.clock.clone()),
        app.clock.clone(),
    );
    assert!(matches!(
        feature
            .score(org.id, org.unit, id, Actor::System)
            .await
            .unwrap(),
        ScoreOutcome::Stored(_)
    ));
}

/// AC 8: after erasures the AI audit chain still verifies, and the erased candidates' entries
/// count in `erased_entries`.
#[tokio::test]
async fn the_ai_audit_chain_verifies_after_erasures_and_counts_erased_entries() {
    let app = AuthApp::new().await;
    let org = org(&app, "erase-chain").await;
    let first = candidate(
        &app,
        &org,
        json!({ "full_name": "First Scored", "email": "first@example.com" }),
    )
    .await;
    let second = candidate(
        &app,
        &org,
        json!({ "full_name": "Second Scored", "email": "second@example.com" }),
    )
    .await;
    let kept = candidate(
        &app,
        &org,
        json!({ "full_name": "Kept Scored", "email": "kept@example.com" }),
    )
    .await;
    for id in [first, second, second, kept] {
        score(&app, &org, id).await;
    }
    let verify = || {
        call(
            &app.router,
            "POST",
            "/v1/ai-audit-logs/verify",
            &org.owner_token,
            None,
        )
    };
    let report = verify().await;
    assert_eq!(report.status, 200, "{}", report.text);
    assert_eq!(
        (
            report.json()["verified"].clone(),
            report.json()["entries"].clone(),
            report.json()["erased_entries"].clone()
        ),
        (json!(true), json!(4), json!(0))
    );

    assert_eq!(
        staff_erase(&app, &org.owner_token, &org, first, true)
            .await
            .status,
        200
    );
    let session = portal_session(&app, &org, second).await;
    let erased = portal_call(
        &app.router,
        "POST",
        "/v1/portal/erasure",
        &session,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(erased.status, 200, "{}", erased.text);

    let report = verify().await.json();
    assert_eq!(report["verified"], true, "{report}");
    assert_eq!(report["entries"], 4);
    assert_eq!(report["erased_entries"], 3);
    assert!(
        report.get("broken_reason").is_none_or(Value::is_null),
        "{report}"
    );
    let mut tx = testing::tenant_tx(&app.pool, org.id).await;
    assert_eq!(
        repo::ai_audit::for_candidate(&mut tx, org.unit, first, None, 100)
            .await
            .unwrap()
            .len(),
        1,
        "the chained rows stay"
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn email_link_reads_the_committed_date_when_a_due_retry_precedes_the_sweep() {
    let app = AuthApp::new().await;
    let org = org(&app, "due-retry").await;
    let id = candidate(
        &app,
        &org,
        json!({"full_name":"Alex Hold","email":"alex@example.com","country_code":"US"}),
    )
    .await;
    let first = staff_erase(&app, &org.owner_token, &org, id, true)
        .await
        .json();
    let path = format!(
        "/v1/portal/requests/{}",
        first["request_id"].as_str().unwrap()
    );
    let due = app.clock.now() + SignedDuration::from_hours(365 * 24);
    assert_eq!(first["execute_after"], due.to_string());
    app.clock.advance(Duration::from_secs(3600));
    let changed = call(
        &app.router,
        "PATCH",
        &format!("/v1/business-units/{}/candidates/{id}", org.unit),
        &org.owner_token,
        Some(json!({"full_name":"Alex Taylor"})),
    )
    .await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    let later = due + SignedDuration::from_hours(1);
    app.clock
        .advance(Duration::from_secs((365 * 24 - 8) * 3600));
    let erasure =
        ats_core::privacy::erasure::Erasure::new(app.pool.clone(), testing::digest_keys());
    let early = ats_core::privacy::sweep::sweep_organization(&erasure, org.id, app.clock.now())
        .await
        .unwrap();
    assert_eq!(early.scheduled_erasures, 0);
    let session = portal_session(&app, &org, id).await;
    let detail = portal_call(&app.router, "GET", &path, &session, None)
        .await
        .json();
    assert_eq!(detail["status"], "scheduled");
    assert_eq!(detail["execute_after"], due.to_string());
    app.clock.advance(Duration::from_secs(7 * 3600 + 1));
    let session = portal_session(&app, &org, id).await;
    for _ in 0..2 {
        let retry = portal_call(
            &app.router,
            "POST",
            "/v1/portal/erasure",
            &session,
            Some(json!({"confirm":true})),
        )
        .await;
        assert_eq!(retry.status, 200, "{}", retry.text);
        assert_eq!(retry.json()["request_id"], first["request_id"]);
        for body in [
            retry.json(),
            portal_call(&app.router, "GET", &path, &session, None)
                .await
                .json(),
        ] {
            assert_eq!(body["status"], "scheduled");
            assert_eq!(body["execute_after"], later.to_string());
        }
    }
    app.clock.advance(Duration::from_secs(17 * 3600 - 1));
    let next = ats_core::privacy::sweep::sweep_organization(&erasure, org.id, app.clock.now())
        .await
        .unwrap();
    assert_eq!(next.scheduled_erasures, 1);
}
