//! ATS-002 S3 AC 5: consent in the privacy portal (consent and privacy spec §7.4; ADR 0004 §1).
//!
//! - a grant records the notice the candidate saw and the session's evidence, and returns a
//!   receipt; granting again under the same notice writes nothing and returns the same receipt;
//! - a withdrawal takes effect at once; withdrawing again writes nothing;
//! - a grant naming a stale notice version or hash is `409 notice-changed` and writes nothing;
//! - a `talent_pool` grant expires after the pack's talent pool validity, on the injectable clock;
//! - every consent write waits for the candidate's row lock first;
//! - the staff candidate response's `consents` summary follows the ledger.

mod common;

use std::time::Duration;

use ats_core::email::RecordingEmailSender;
use ats_core::ids::CandidateId;
use ats_core::testing;
use ats_core::testing::resumes::queued_purges;
use common::AuthApp;
use common::portal::{correct_email_during, create_candidate, portal_call};
use common::team::{CommitFault, Org, assert_problem, org};
use serde_json::{Value, json};
use std::sync::Arc;

const EVIDENCE: &str = "evidence-consents@ats.veytor.test";

struct Portal {
    app: AuthApp,
    acme: Org,
    candidate: CandidateId,
    cookie: String,
}

async fn portal() -> Portal {
    let app = AuthApp::with_email(Arc::new(RecordingEmailSender::new())).await;
    let acme = org(&app, "acme").await;
    let email = format!("consent-{}@example.com", uuid::Uuid::new_v4().simple());
    let created = create_candidate(
        &app,
        &acme.owner_token,
        acme.unit,
        json!({ "full_name": "Ana Souza", "email": email }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let candidate = CandidateId::from_uuid(
        uuid::Uuid::parse_str(created.json()["id"].as_str().unwrap()).unwrap(),
    );
    let cookie = session(&app, &acme, candidate, common::start_time()).await;
    Portal {
        app,
        acme,
        candidate,
        cookie,
    }
}

/// A portal session of `candidate` opened at `now`.
async fn session(app: &AuthApp, org: &Org, candidate: CandidateId, now: jiff::Timestamp) -> String {
    let (_, token) = common::portal::insert_portal_session(
        &app.pool, org.id, org.unit, candidate, EVIDENCE, now,
    )
    .await;
    token.cookie_value().to_owned()
}

impl Portal {
    async fn me(&self) -> Value {
        let response =
            portal_call(&self.app.router, "GET", "/v1/portal/me", &self.cookie, None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    }

    /// The current notice of `purpose`: `(version, sha256)`.
    async fn notice(&self, purpose: &str) -> (u64, String) {
        let me = self.me().await;
        let notice = &me["notices"][purpose];
        (
            notice["version"].as_u64().unwrap(),
            notice["sha256"].as_str().unwrap().to_owned(),
        )
    }

    async fn decide(
        &self,
        purpose: &str,
        action: &str,
        notice: &(u64, String),
    ) -> common::TestResponse {
        portal_call(
            &self.app.router,
            "PUT",
            &format!("/v1/portal/consents/{purpose}"),
            &self.cookie,
            Some(json!({
                "action": action,
                "notice_version": notice.0,
                "notice_sha256": notice.1,
            })),
        )
        .await
    }

    /// The candidate's ledger rows, every column as text, in system scope.
    async fn ledger(&self) -> Vec<String> {
        testing::snapshot(&self.app.pool, "privacy_consents")
            .await
            .into_iter()
            .filter(|row| row.contains(&self.candidate.to_string()))
            .collect()
    }

    /// The staff candidate response's `consents` summary.
    async fn staff_summary(&self) -> Value {
        let response = common::call(
            &self.app.router,
            "GET",
            &format!(
                "/v1/business-units/{}/candidates/{}",
                self.acme.unit, self.candidate
            ),
            &self.acme.owner_token,
            None,
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()["consents"].clone()
    }

    /// The trail rows of `action` about the candidate.
    async fn trail(&self, action: &str) -> Vec<String> {
        testing::snapshot(&self.app.pool, "audit_logs")
            .await
            .into_iter()
            .filter(|row| row.contains(action) && row.contains(&self.candidate.to_string()))
            .collect()
    }
}

#[tokio::test]
async fn grant_and_withdraw_write_one_row_each_with_receipts_and_evidence() {
    let p = portal().await;
    for purpose in ["ai_scoring", "interview_recording", "talent_pool"] {
        assert_eq!(
            p.staff_summary().await[purpose]["status"],
            "none",
            "{purpose}"
        );
    }
    let notice = p.notice("ai_scoring").await;

    let granted = p.decide("ai_scoring", "grant", &notice).await;
    assert_eq!(granted.status, 200, "{}", granted.text);
    let body = granted.json();
    assert_eq!(body["purpose"], "ai_scoring");
    assert_eq!(body["status"], "active");
    assert_eq!(body["expires_at"], Value::Null);
    let receipt = &body["receipt"];
    assert_eq!(receipt["action"], "granted");
    assert_eq!(receipt["purpose"], "ai_scoring");
    assert_eq!(receipt["organization_name"], "acme Inc.");
    assert_eq!(receipt["notice"]["version"], notice.0);
    assert_eq!(receipt["notice"]["sha256"], notice.1);
    assert!(!receipt["business_unit_name"].as_str().unwrap().is_empty());
    assert!(!receipt["notice"]["text"].as_str().unwrap().is_empty());
    let grant_id = receipt["consent_id"].as_str().unwrap().to_owned();

    // The portal runs the resume hooks on a grant of AI scoring.
    let candidate = p.candidate.as_uuid();
    assert_eq!(queued_purges(&p.app.pool, candidate).await, 1);

    let ledger = p.ledger().await;
    assert_eq!(ledger.len(), 1, "{ledger:?}");
    assert!(ledger[0].contains(EVIDENCE), "{}", ledger[0]);
    assert!(ledger[0].contains(&grant_id));
    assert_eq!(p.staff_summary().await["ai_scoring"]["status"], "active");
    assert_eq!(
        p.me().await["consents"]["ai_scoring"]["receipt_id"],
        grant_id
    );

    // Granting again under the same notice writes nothing and returns the same receipt.
    let again = p.decide("ai_scoring", "grant", &notice).await;
    assert_eq!(again.status, 200, "{}", again.text);
    assert_eq!(again.json()["receipt"]["consent_id"], grant_id);
    assert_eq!(p.ledger().await.len(), 1);

    let read = portal_call(
        &p.app.router,
        "GET",
        &format!("/v1/portal/consents/receipts/{grant_id}"),
        &p.cookie,
        None,
    )
    .await;
    assert_eq!(read.status, 200, "{}", read.text);
    assert_eq!(read.json(), body["receipt"]);

    // A withdrawal takes effect at once, under the notice of the grant.
    let withdrawn = p.decide("ai_scoring", "withdraw", &notice).await;
    assert_eq!(withdrawn.status, 200, "{}", withdrawn.text);
    assert_eq!(queued_purges(&p.app.pool, candidate).await, 2);
    assert_eq!(withdrawn.json()["status"], "withdrawn");
    assert_eq!(withdrawn.json()["receipt"]["action"], "withdrawn");
    let withdrawal_id = withdrawn.json()["receipt"]["consent_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(withdrawal_id, grant_id);
    let ledger = p.ledger().await;
    assert_eq!(ledger.len(), 2, "{ledger:?}");
    assert!(
        ledger.iter().all(|row| row.contains(EVIDENCE)),
        "{ledger:?}"
    );
    assert_eq!(p.staff_summary().await["ai_scoring"]["status"], "withdrawn");

    // Withdrawing what is not active writes nothing, also for a purpose never granted.
    let again = p.decide("ai_scoring", "withdraw", &notice).await;
    assert_eq!(again.status, 200, "{}", again.text);
    assert_eq!(again.json()["receipt"]["consent_id"], withdrawal_id);
    let never = p.decide("interview_recording", "withdraw", &notice).await;
    assert_eq!(never.status, 200, "{}", never.text);
    assert_eq!(never.json()["status"], "none");
    assert_eq!(never.json()["receipt"], Value::Null);
    assert_eq!(p.ledger().await.len(), 2);

    // One trail row per ledger row, naming the consent and the session, never PII.
    assert_eq!(p.trail("consent.granted").await.len(), 1);
    assert_eq!(p.trail("consent.withdrawn").await.len(), 1);
    assert!(p.trail("consent.granted").await[0].contains(&grant_id));
}

#[tokio::test]
async fn a_stale_notice_is_notice_changed_and_writes_nothing() {
    let p = portal().await;
    let (version, sha256) = p.notice("ai_scoring").await;
    let stale_version = p
        .decide("ai_scoring", "grant", &(version + 1, sha256.clone()))
        .await;
    assert_problem(&stale_version, 409, "notice-changed");
    let stale_hash = p
        .decide("ai_scoring", "grant", &(version, "0".repeat(64)))
        .await;
    assert_problem(&stale_hash, 409, "notice-changed");
    let unknown = p.decide("marketing", "grant", &(version, sha256)).await;
    assert_problem(&unknown, 404, "not-found");
    assert!(p.ledger().await.is_empty());
    assert!(p.trail("consent.").await.is_empty());
}

#[tokio::test]
async fn a_talent_pool_grant_expires_after_the_pack_validity() {
    let p = portal().await;
    let notice = p.notice("talent_pool").await;
    let granted = p.decide("talent_pool", "grant", &notice).await;
    assert_eq!(granted.status, 200, "{}", granted.text);
    // The `br` pack keeps a talent pool grant for 24 months.
    assert_eq!(granted.json()["expires_at"], "2028-11-30T10:00:00Z");
    assert_eq!(
        granted.json()["receipt"]["expires_at"],
        "2028-11-30T10:00:00Z"
    );
    assert_eq!(
        p.staff_summary().await["talent_pool"]["expires_at"],
        "2028-11-30T10:00:00Z"
    );

    // One second before it expires, it is active; at the expiry, it is expired.
    let start = common::start_time();
    let to_expiry = Duration::from_secs(731 * 24 * 3600);
    p.app.clock.advance(to_expiry - Duration::from_secs(1));
    let before = session(
        &p.app,
        &p.acme,
        p.candidate,
        start + (to_expiry - Duration::from_secs(1)),
    )
    .await;
    let me = portal_call(&p.app.router, "GET", "/v1/portal/me", &before, None).await;
    assert_eq!(me.json()["consents"]["talent_pool"]["status"], "active");
    p.app.clock.advance(Duration::from_secs(1));
    let after = session(&p.app, &p.acme, p.candidate, start + to_expiry).await;
    let me = portal_call(&p.app.router, "GET", "/v1/portal/me", &after, None).await;
    assert_eq!(me.json()["consents"]["talent_pool"]["status"], "expired");
    // Staff see it expired too, in a session opened at the new time.
    let staff = testing::insert_session(&p.app.pool, p.acme.id, p.acme.owner, start + to_expiry)
        .await
        .cookie_value()
        .to_owned();
    let response = common::call(
        &p.app.router,
        "GET",
        &format!(
            "/v1/business-units/{}/candidates/{}",
            p.acme.unit, p.candidate
        ),
        &staff,
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(
        response.json()["consents"]["talent_pool"]["status"],
        "expired"
    );
}

#[tokio::test]
async fn every_consent_write_waits_for_the_candidate_row_first() {
    let p = portal().await;
    let notice = p.notice("ai_scoring").await;
    let mut holder = testing::tenant_tx(&p.app.pool, p.acme.id).await;
    testing::try_execute(
        &mut holder,
        "SELECT 1 FROM candidates WHERE organization_id = $1 AND id = $2 FOR UPDATE",
        p.acme.id.as_uuid(),
        p.candidate.as_uuid(),
    )
    .await
    .expect("lock the candidate");
    let pid = testing::backend_pid(&mut holder).await;
    let router = p.app.router.clone();
    let cookie = p.cookie.clone();
    let write = tokio::spawn(async move {
        portal_call(
            &router,
            "PUT",
            "/v1/portal/consents/ai_scoring",
            &cookie,
            Some(json!({
                "action": "grant",
                "notice_version": notice.0,
                "notice_sha256": notice.1,
            })),
        )
        .await
    });
    // The write is queued on the candidate's row, so the ledger is still empty.
    testing::until_waiters_on(&p.app.pool, pid, 1).await;
    assert!(!write.is_finished());
    assert!(p.ledger().await.is_empty());
    holder.commit().await.unwrap();
    let response = write.await.unwrap();
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(p.ledger().await.len(), 1);
}

#[tokio::test]
async fn a_consent_decision_waiting_on_the_candidate_cannot_use_a_revoked_session() {
    let p = portal().await;
    let notice = p.notice("ai_scoring").await;
    let rejected = correct_email_during(
        &p.app,
        &p.acme,
        p.candidate,
        "corrected@example.com",
        p.decide("ai_scoring", "grant", &notice),
    )
    .await;
    assert_problem(&rejected, 401, "unauthenticated");
    assert!(p.ledger().await.is_empty());
    assert!(p.trail("consent.granted").await.is_empty());
}

#[tokio::test]
async fn overview_reference_is_stable_and_changes_after_a_new_sign_in() {
    let p = portal().await;
    let overview = p.me().await;
    let reference = overview["session_reference"]
        .as_str()
        .expect("session reference");
    assert!(!reference.is_empty());
    assert_ne!(reference, p.cookie);
    assert_eq!(p.me().await["session_reference"], reference);
    let replacement = session(&p.app, &p.acme, p.candidate, common::start_time()).await;
    let next = portal_call(&p.app.router, "GET", "/v1/portal/me", &replacement, None).await;
    assert_eq!(next.status, 200);
    assert_ne!(next.json()["session_reference"], reference);
}

#[tokio::test]
async fn a_grant_with_a_lost_acknowledgment_reports_an_unknown_outcome() {
    let p = portal().await;
    let notice = p.notice("ai_scoring").await;
    // The proxy loses the acknowledgment of the transaction that writes the ledger, not of the
    // session's admission before it.
    let fault = CommitFault::targeted(&p.app, "INSERT INTO privacy_consents", false, None).await;
    fault.arm();
    let lost = portal_call(
        &fault.router,
        "PUT",
        "/v1/portal/consents/ai_scoring",
        &p.cookie,
        Some(json!({
            "action": "grant",
            "notice_version": notice.0,
            "notice_sha256": notice.1,
        })),
    )
    .await;
    assert!(fault.spent());
    assert_problem(&lost, 503, "outcome-unknown");
    assert!(!lost.headers.contains_key("retry-after"));
    assert_eq!(p.me().await["consents"]["ai_scoring"]["status"], "active");

    // The candidate withdraws in another session. Nothing asks the first client to send its
    // grant again, so the withdrawal stands.
    let other = session(&p.app, &p.acme, p.candidate, common::start_time()).await;
    let withdrawn = portal_call(
        &p.app.router,
        "PUT",
        "/v1/portal/consents/ai_scoring",
        &other,
        Some(json!({
            "action": "withdraw",
            "notice_version": notice.0,
            "notice_sha256": notice.1,
        })),
    )
    .await;
    assert_eq!(withdrawn.status, 200, "{}", withdrawn.text);
    assert_eq!(
        p.me().await["consents"]["ai_scoring"]["status"],
        "withdrawn"
    );
    assert_eq!(p.ledger().await.len(), 2);
    assert_eq!(p.trail("consent.granted").await.len(), 1);
    assert_eq!(p.trail("consent.withdrawn").await.len(), 1);
}

#[tokio::test]
async fn a_consent_decision_that_times_out_on_the_candidate_lock_writes_nothing() {
    let p = portal().await;
    let notice = p.notice("ai_scoring").await;
    let mut holder = testing::tenant_tx(&p.app.pool, p.acme.id).await;
    testing::try_execute(
        &mut holder,
        "SELECT 1 FROM candidates WHERE organization_id = $1 AND id = $2 FOR UPDATE",
        p.acme.id.as_uuid(),
        p.candidate.as_uuid(),
    )
    .await
    .expect("lock the candidate");

    let refused = p.decide("ai_scoring", "grant", &notice).await;
    assert_problem(&refused, 503, "service-unavailable");
    holder.commit().await.unwrap();
    assert!(p.ledger().await.is_empty());
    assert!(p.trail("consent.granted").await.is_empty());
}
