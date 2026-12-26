//! ATS-002 I3, staff-recorded consent withdrawal (consent spec §7.11): the route writes
//! `withdrawn` with `source: staff_recorded` under `privacy.manage`, idempotently, and never a
//! grant.

mod common;

use ats_core::ai::Clock;
use ats_core::country_packs::{CountryCode, Purpose};
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::guard::require_active_consent;
use ats_core::privacy::notice_minimums::install_notice_minimums;
use ats_core::testing;
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::resumes::queued_purges;
use common::team::{Org, assert_problem, org};
use common::{AuthApp, TestResponse, call};
use jiff::SignedDuration;
use serde_json::{Value, json};

struct Fixture {
    app: AuthApp,
    org: Org,
    candidate: String,
}

async fn fixture() -> Fixture {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let created = common::portal::create_candidate(
        &app,
        &org.owner_token,
        org.unit,
        json!({ "full_name": "Ana Souza", "email": "ana@example.com" }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let candidate = created.json()["id"].as_str().unwrap().to_owned();
    append_consent(
        &app.pool,
        org.id,
        org.unit,
        ats_core::ids::CandidateId::from_uuid(uuid::Uuid::parse_str(&candidate).unwrap()),
        Purpose::AiScoring,
        ConsentAction::Granted,
        999,
        None,
        app.clock.now(),
    )
    .await;
    Fixture {
        app,
        org,
        candidate,
    }
}

impl Fixture {
    async fn withdraw(&self, body: Value) -> TestResponse {
        call(
            &self.app.router,
            "POST",
            &format!(
                "/v1/business-units/{}/candidates/{}/consents/ai_scoring/withdrawal",
                self.org.unit, self.candidate
            ),
            &self.org.owner_token,
            Some(body),
        )
        .await
    }

    async fn purges(&self) -> i64 {
        let candidate = uuid::Uuid::parse_str(&self.candidate).unwrap();
        queued_purges(&self.app.pool, candidate).await
    }

    fn body(identity_checked: bool) -> Value {
        json!({
            "received_via": "in_person",
            "received_on": "2026-11-30",
            "identity_checked": identity_checked,
        })
    }

    /// The candidate's ledger rows holding `action`, as text.
    async fn rows(&self, action: &str) -> Vec<String> {
        testing::snapshot(&self.app.pool, "privacy_consents")
            .await
            .into_iter()
            .filter(|row| row.contains(&self.candidate) && row.contains(action))
            .collect()
    }
}

#[tokio::test]
async fn a_staff_withdrawal_writes_staff_recorded_once_and_needs_the_statement() {
    let f = fixture().await;
    let refused = f.withdraw(Fixture::body(false)).await;
    assert_problem(&refused, 422, "validation-failed");
    assert!(f.rows("withdrawn").await.is_empty());

    let done = f.withdraw(Fixture::body(true)).await;
    assert_eq!(done.status, 200, "{}", done.text);
    assert_eq!(done.json()["status"], "withdrawn");
    let rows = f.rows("withdrawn").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].contains("staff_recorded"), "{}", rows[0]);

    assert_eq!(f.purges().await, 1);

    // Idempotent: the purpose is no longer active.
    let again = f.withdraw(Fixture::body(true)).await;
    assert_eq!(again.status, 200, "{}", again.text);
    assert_eq!(again.json()["status"], "withdrawn");
    assert_eq!(f.rows("withdrawn").await.len(), 1);

    // The staff candidate summary follows the ledger.
    let candidate = call(
        &f.app.router,
        "GET",
        &format!(
            "/v1/business-units/{}/candidates/{}",
            f.org.unit, f.candidate
        ),
        &f.org.owner_token,
        None,
    )
    .await;
    assert_eq!(
        candidate.json()["consents"]["ai_scoring"]["status"],
        "withdrawn"
    );

    // After the erasure the candidate answers `410`.
    let erased = call(
        &f.app.router,
        "POST",
        &format!(
            "/v1/business-units/{}/candidates/{}/erasure",
            f.org.unit, f.candidate
        ),
        &f.org.owner_token,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_problem(
        &f.withdraw(Fixture::body(true)).await,
        410,
        "candidate-anonymized",
    );
}

/// A corrected contact changes which resumes may be read, and can withdraw a screening grant.
#[tokio::test]
async fn a_contact_correction_runs_the_resume_hooks() {
    let f = fixture().await;
    let update = async |body: Value| {
        let path = format!(
            "/v1/business-units/{}/candidates/{}",
            f.org.unit, f.candidate
        );
        let response = call(
            &f.app.router,
            "PATCH",
            &path,
            &f.org.owner_token,
            Some(body),
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.text);
    };
    update(json!({ "full_name": "Ana Maria Souza" })).await;
    assert_eq!(f.purges().await, 0);
    // Without a resume there is nothing to purge, and the queue is not touched.
    update(json!({ "email": "other@example.com" })).await;
    assert_eq!(f.purges().await, 0);

    let mut tx = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(f.org.id.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id,
             kind, object_key, content_kind, size_bytes, sha256, created_at, channel,
             review_status)
         VALUES (gen_random_uuid(), $1, $2, $3, 'resume', 'resumes/correction', 'pdf', 10,
             encode(sha256('resume'), 'hex'), now(), 'staff_upload', 'accepted')",
    )
    .bind(f.org.id.as_uuid())
    .bind(f.org.unit.as_uuid())
    .bind(uuid::Uuid::parse_str(&f.candidate).unwrap())
    .execute(&mut *tx)
    .await
    .expect("store a resume");
    tx.commit().await.unwrap();
    update(json!({ "email": "new@example.com" })).await;
    assert_eq!(f.purges().await, 1);
}

#[tokio::test]
async fn an_unknown_purpose_is_not_found() {
    let f = fixture().await;
    let response = call(
        &f.app.router,
        "POST",
        &format!(
            "/v1/business-units/{}/candidates/{}/consents/marketing/withdrawal",
            f.org.unit, f.candidate
        ),
        &f.org.owner_token,
        Some(Fixture::body(true)),
    )
    .await;
    assert_problem(&response, 404, "not-found");
}

#[tokio::test]
async fn the_audit_row_of_a_staff_withdrawal_keeps_the_date_entered() {
    let f = fixture().await;
    // A day earlier, so the date entered differs from the day the row is written.
    let mut tx = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE candidates SET created_at = created_at - interval '1 day'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let entered = (f.app.clock.now() - SignedDuration::from_hours(24)).to_string()[..10].to_owned();
    let mut body = Fixture::body(true);
    body["received_on"] = json!(entered);
    let done = f.withdraw(body).await;
    assert_eq!(done.status, 200, "{}", done.text);
    let mut tx = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let details: Value =
        sqlx::query_scalar("SELECT details FROM audit_logs WHERE action = 'consent.withdrawn'")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(details["received_on"], entered.as_str(), "{details}");
}

/// While an old and a new version run together, the table holds a minimum above this process's
/// pack: the staff summary, the recorded withdrawal, and the portal read it as the guard does.
#[tokio::test]
async fn a_minimum_above_the_packs_is_read_as_the_guard_reads_it() {
    let f = fixture().await;
    let raised: Vec<_> = CountryCode::all()
        .map(|country| (country, Purpose::AiScoring, 1000))
        .collect();
    install_notice_minimums(&f.app.pool, &raised).await.unwrap();
    let candidate =
        ats_core::ids::CandidateId::from_uuid(uuid::Uuid::parse_str(&f.candidate).unwrap());

    let mut tx = testing::tenant_tx(&f.app.pool, f.org.id).await;
    let guard = require_active_consent(
        &mut tx,
        f.org.unit,
        candidate,
        Purpose::AiScoring,
        f.app.clock.now(),
    )
    .await;
    assert!(guard.is_err(), "the guard refuses the grant");
    drop(tx);

    let staff = call(
        &f.app.router,
        "GET",
        &format!(
            "/v1/business-units/{}/candidates/{}",
            f.org.unit, f.candidate
        ),
        &f.org.owner_token,
        None,
    )
    .await;
    assert_eq!(staff.json()["consents"]["ai_scoring"]["status"], "expired");

    let (_, token) = common::portal::insert_portal_session(
        &f.app.pool,
        f.org.id,
        f.org.unit,
        candidate,
        "evidence@ats.veytor.test",
        f.app.clock.now(),
    )
    .await;
    let me = common::portal::portal_call(
        &f.app.router,
        "GET",
        "/v1/portal/me",
        token.cookie_value(),
        None,
    )
    .await;
    assert_eq!(me.status, 200, "{}", me.text);
    assert_eq!(me.json()["consents"]["ai_scoring"]["status"], "expired");

    // The portal's own decision reads it too: there is no active grant to withdraw.
    let notice = &me.json()["notices"]["ai_scoring"];
    let decided = common::portal::portal_call(
        &f.app.router,
        "PUT",
        "/v1/portal/consents/ai_scoring",
        token.cookie_value(),
        Some(json!({
            "action": "withdraw",
            "notice_version": notice["version"],
            "notice_sha256": notice["sha256"],
        })),
    )
    .await;
    assert_eq!(decided.status, 200, "{}", decided.text);
    assert_eq!(decided.json()["status"], "expired");

    let done = f.withdraw(Fixture::body(true)).await;
    assert_eq!(done.status, 200, "{}", done.text);
    assert_eq!(done.json()["status"], "expired");
    assert!(f.rows("withdrawn").await.is_empty());
}
