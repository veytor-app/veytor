//! ATS-002 I3, the grant gate (ADR 0010 section 5, **A phone session is limited, in three
//! tiers**): a session that a phone code opened reads and withdraws, and grants only when the
//! number is enrolled, the code was requested after the enrollment, and one record holds it.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ats_core::ai::Clock;
use ats_core::identity::{CodeMessage, RecordingCodeChannel};
use ats_core::testing;
use common::portal::{create_candidate, portal_call, portal_request};
use common::team::{Org, assert_problem, org};
use common::{AuthApp, TestResponse, send};
use serde_json::{Value, json};

const PHONE: &str = "+14155550100";

fn next_peer() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    format!("198.52.{}.{}", (n >> 8) & 255, n & 255)
}

struct Fixture {
    app: AuthApp,
    org: Org,
    channel: Arc<RecordingCodeChannel>,
    router: axum::Router,
}

async fn fixture() -> Fixture {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let channel = Arc::new(RecordingCodeChannel::new());
    let router = app.router_with_code_channel(channel.clone());
    Fixture {
        app,
        org,
        channel,
        router,
    }
}

impl Fixture {
    async fn candidate(&self, unit: ats_core::ids::BusinessUnitId, name: &str) {
        let response = create_candidate(
            &self.app,
            &self.org.owner_token,
            unit,
            json!({ "full_name": name, "phone": PHONE }),
        )
        .await;
        assert_eq!(response.status, 201, "{}", response.text);
    }

    async fn post(&self, uri: &str, body: Value) -> TestResponse {
        send(
            &self.router,
            portal_request("POST", uri, None, Some(&body), &next_peer()),
        )
        .await
    }

    /// Requests a code and verifies it. Returns the response of the verification.
    async fn verify(&self) -> TestResponse {
        let accepted = self
            .post(
                "/v1/portal/codes",
                json!({ "organization_slug": "acme", "phone": PHONE }),
            )
            .await;
        self.app.background.idle().await;
        let code = match &self.channel.sent().last().expect("a code was sent").message {
            CodeMessage::Code { code } => code.clone(),
            other => panic!("unexpected message {other:?}"),
        };
        self.post(
            "/v1/portal/codes/verify",
            json!({ "challenge_token": accepted.json()["challenge_token"], "code": code }),
        )
        .await
    }

    /// A staff identity check enrolls the phone: the date and a point in the order of issuance.
    async fn enroll(&self, name: &str) {
        let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
        testing::execute_plain(
            &mut tx,
            &format!(
                "UPDATE candidates SET phone_enrolled_at = '{}'::timestamptz,
                    phone_enrollment_seq = nextval('identity_order_seq')
                 WHERE full_name = '{name}'",
                self.app.clock.now()
            ),
        )
        .await;
        tx.commit().await.expect("commit");
    }

    async fn decide(&self, cookie: &str, me: &Value, action: &str) -> TestResponse {
        let notice = &me["notices"]["ai_scoring"];
        portal_call(
            &self.router,
            "PUT",
            "/v1/portal/consents/ai_scoring",
            cookie,
            Some(json!({
                "action": action,
                "notice_version": notice["version"],
                "notice_sha256": notice["sha256"],
            })),
        )
        .await
    }
}

#[tokio::test]
async fn an_unenrolled_phone_reads_and_withdraws_but_never_grants() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    let verified = f.verify().await;
    assert_eq!(verified.status, 200, "{}", verified.text);
    let cookie = verified.portal_cookie();
    let me = verified.json();
    let refused = f.decide(&cookie, &me, "grant").await;
    assert_problem(&refused, 403, "consent.phone_not_enrolled");
    let withdrawn = f.decide(&cookie, &me, "withdraw").await;
    assert_eq!(withdrawn.status, 200, "{}", withdrawn.text);
}

#[tokio::test]
async fn a_session_opened_before_the_enrollment_never_grants_and_a_later_one_does() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    let before = f.verify().await;
    let old_cookie = before.portal_cookie();
    f.enroll("Ana").await;
    let still = f.decide(&old_cookie, &before.json(), "grant").await;
    assert_problem(&still, 403, "consent.phone_not_enrolled");
    let withdrawn = f.decide(&old_cookie, &before.json(), "withdraw").await;
    assert_eq!(withdrawn.status, 200);

    let after = f.verify().await;
    let granted = f
        .decide(&after.portal_cookie(), &after.json(), "grant")
        .await;
    assert_eq!(granted.status, 200, "{}", granted.text);
}

#[tokio::test]
async fn an_enrolled_phone_lapses_after_twelve_months() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    f.enroll("Ana").await;
    let signed_in = f.verify().await;
    let cookie = signed_in.portal_cookie();
    let me = signed_in.json();
    assert_eq!(f.decide(&cookie, &me, "grant").await.status, 200);
    // The sign-in refreshed the date; a year later the phone needs a new staff check.
    f.app
        .clock
        .advance(std::time::Duration::from_secs(366 * 24 * 3600));
    let late = f.verify().await;
    let refused = f.decide(&late.portal_cookie(), &late.json(), "grant").await;
    assert_problem(&refused, 403, "consent.phone_not_enrolled");
}

#[tokio::test]
async fn a_number_held_by_two_records_reads_and_withdraws_but_never_grants() {
    let f = fixture().await;
    let berlin = testing::create_business_unit(&f.app.pool, f.org.id, "Berlin").await;
    f.candidate(f.org.unit, "Ana").await;
    f.enroll("Ana").await;
    f.candidate(berlin, "Bruno").await;
    let listing = f.verify().await;
    let unit = listing.json()["units"]
        .as_array()
        .unwrap()
        .iter()
        .find(|unit| unit["business_unit_name"] != "Berlin")
        .cloned()
        .expect("the first unit");
    let selected = f
        .post(
            "/v1/portal/codes/select",
            json!({ "selection_token": unit["selection_token"] }),
        )
        .await;
    assert_eq!(selected.status, 200, "{}", selected.text);
    let cookie = selected.portal_cookie();
    let refused = f.decide(&cookie, &selected.json(), "grant").await;
    assert_problem(&refused, 403, "consent.phone_shared_number");
    let withdrawn = f.decide(&cookie, &selected.json(), "withdraw").await;
    assert_eq!(withdrawn.status, 200);
}

#[tokio::test]
async fn an_enrolled_phone_reads_its_record_but_no_policy_dates_evaluations_or_deadlines() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    f.enroll("Ana").await;
    let verified = f.verify().await;
    assert_eq!(verified.status, 200, "{}", verified.text);
    let cookie = verified.portal_cookie();
    let me = verified.json();
    assert_eq!(me["candidate"]["full_name"], "Ana");
    assert_eq!(me["candidate"]["phone"], PHONE);
    assert_eq!(me["can_grant_consent"], true);
    assert!(me["grant_blocked_reason"].is_null());
    assert!(me["ai_evaluations"].is_null());
    assert!(me["profile"]["retention_until"].is_null());
    assert!(me["profile"]["legal_hold_until"].is_null());
    assert!(me["profile"]["response_days"]["export"].is_u64());

    let filed = portal_call(
        &f.router,
        "POST",
        "/v1/portal/requests",
        &cookie,
        Some(json!({ "kind": "human_review", "message": "Review my application." })),
    )
    .await;
    assert_eq!(filed.status, 201, "{}", filed.text);
    let again = portal_call(&f.router, "GET", "/v1/portal/me", &cookie, None).await;
    let requests = again.json()["requests"].as_array().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert!(requests[0]["due_at"].is_null());
    assert!(requests[0].get("has_response").is_none());
    assert!(requests[0]["created_at"].is_string());
}

#[tokio::test]
async fn a_phone_session_renders_the_notices_neutrally_in_the_asked_locale() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    let verified = f.verify().await;
    let cookie = verified.portal_cookie();
    let english = verified.json();
    let privacy = english["notices"]["privacy"]["text"].as_str().unwrap();
    assert!(privacy.contains("as long as the law and our retention policy allow"));
    assert!(!privacy.contains("days after your last activity"));
    let portuguese = portal_call(
        &f.router,
        "GET",
        "/v1/portal/me?locale=pt-BR",
        &cookie,
        None,
    )
    .await;
    assert_eq!(portuguese.status, 200, "{}", portuguese.text);
    let text = portuguese.json()["notices"]["privacy"]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(text.contains("pelo tempo que a lei"), "{text}");
    // The hash is the template's, in the locale shown.
    assert_ne!(
        portuguese.json()["notices"]["privacy"]["sha256"],
        english["notices"]["privacy"]["sha256"]
    );
    let invalid = portal_call(&f.router, "GET", "/v1/portal/me?locale=fr", &cookie, None).await;
    assert_problem(&invalid, 422, "validation-failed");
}

#[tokio::test]
async fn a_phone_session_never_exports_erases_or_reads_a_request_text() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    f.enroll("Ana").await;
    let verified = f.verify().await;
    let cookie = verified.portal_cookie();

    let export = portal_call(&f.router, "GET", "/v1/portal/export", &cookie, None).await;
    assert_problem(&export, 403, "identity-check-required");
    let erasure = portal_call(
        &f.router,
        "POST",
        "/v1/portal/erasure",
        &cookie,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_problem(&erasure, 403, "identity-check-required");
    // Neither touched the candidate.
    let still = portal_call(&f.router, "GET", "/v1/portal/me", &cookie, None).await;
    assert_eq!(still.status, 200);

    let filed = portal_call(
        &f.router,
        "POST",
        "/v1/portal/requests",
        &cookie,
        Some(json!({ "kind": "dispute", "message": "CANARY-MESSAGE-7f3a" })),
    )
    .await;
    assert_eq!(filed.status, 201, "{}", filed.text);
    assert!(!filed.text.contains("CANARY"), "{}", filed.text);
    let id = filed.json()["id"].as_str().unwrap().to_owned();
    // Staff answered it, quoting something the person must not read in a phone session.
    let mut tx = testing::tenant_tx(&f.app.pool, f.org.id).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE privacy_requests SET response = 'CANARY-RESPONSE-91bc',
                    status = 'completed', resolution = 'changed',
                    completed_at = '{}'::timestamptz
             WHERE id = '{id}'",
            f.app.clock.now()
        ),
    )
    .await;
    tx.commit().await.expect("commit");

    let detail = portal_call(
        &f.router,
        "GET",
        &format!("/v1/portal/requests/{id}"),
        &cookie,
        None,
    )
    .await;
    assert_eq!(detail.status, 200, "{}", detail.text);
    assert_eq!(detail.json()["status"], "completed");
    assert!(detail.json()["due_at"].is_null());
    let me = portal_call(&f.router, "GET", "/v1/portal/me", &cookie, None).await;
    for body in [&detail.text, &me.text] {
        assert!(!body.contains("CANARY"), "{body}");
    }
    let keys: Vec<_> = detail.json().as_object().unwrap().keys().cloned().collect();
    for key in keys {
        assert!(
            [
                "id",
                "kind",
                "status",
                "received_via",
                "created_at",
                "due_at",
                "completed_at"
            ]
            .contains(&key.as_str()),
            "unexpected field {key}"
        );
    }
}
