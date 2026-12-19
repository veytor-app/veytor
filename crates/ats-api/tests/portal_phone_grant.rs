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

    /// The candidate named `name` of the first unit: its ID and current `phone_revision`.
    async fn find(&self, name: &str) -> (String, i64) {
        let listed = common::call(
            &self.app.router,
            "GET",
            &format!("/v1/business-units/{}/candidates", self.org.unit),
            &self.org.owner_token,
            None,
        )
        .await;
        let item = listed.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["full_name"] == name)
            .cloned()
            .expect("the candidate");
        (
            item["id"].as_str().unwrap().to_owned(),
            item["phone_revision"].as_i64().unwrap(),
        )
    }

    /// A staff identity check that names the phone, as the user saw it on the candidate page.
    async fn enroll_with(&self, name: &str, body: impl FnOnce(i64) -> Value) -> TestResponse {
        let (id, revision) = self.find(name).await;
        common::call(
            &self.app.router,
            "POST",
            &format!(
                "/v1/business-units/{}/candidates/{id}/phone-enrollment",
                self.org.unit
            ),
            &self.org.owner_token,
            Some(body(revision)),
        )
        .await
    }

    /// A staff identity check enrolls the phone.
    async fn enroll(&self, name: &str) {
        let today = self.app.clock.now().to_string()[..10].to_owned();
        let response = self
            .enroll_with(name, |revision| {
                json!({
                    "received_via": "in_person", "received_on": today,
                    "identity_checked": true, "phone_checked": true,
                    "phone_revision": revision,
                })
            })
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
        assert!(response.json()["phone_enrolled_at"].is_string());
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

#[tokio::test]
async fn a_staff_statement_enrolls_the_phone_only_when_it_is_complete_and_current() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    let today = f.app.clock.now().to_string()[..10].to_owned();
    let statement = |revision: i64| {
        json!({
            "received_via": "phone_call", "received_on": today,
            "identity_checked": true, "phone_checked": true, "phone_revision": revision,
        })
    };
    // A number staff typed is not enrolled.
    let (_, revision) = f.find("Ana").await;
    let listed = common::call(
        &f.app.router,
        "GET",
        &format!("/v1/business-units/{}/candidates", f.org.unit),
        &f.org.owner_token,
        None,
    )
    .await;
    assert!(listed.json()["items"][0]["phone_enrolled_at"].is_null());

    for (field, value) in [
        ("identity_checked", json!(false)),
        ("phone_checked", json!(false)),
        ("received_via", json!("telepathy")),
        ("received_on", json!("2999-01-01")),
    ] {
        let mut body = statement(revision);
        body[field] = value;
        let response = f.enroll_with("Ana", |_| body).await;
        assert_eq!(response.status, 422, "{field}: {}", response.text);
    }
    let stale = f
        .enroll_with("Ana", |revision| statement(revision + 1))
        .await;
    assert_problem(&stale, 409, "candidate.phone_changed");
    let still = common::call(
        &f.app.router,
        "GET",
        &format!("/v1/business-units/{}/candidates", f.org.unit),
        &f.org.owner_token,
        None,
    )
    .await;
    assert!(still.json()["items"][0]["phone_enrolled_at"].is_null());

    let enrolled = f.enroll_with("Ana", statement).await;
    assert_eq!(enrolled.status, 200, "{}", enrolled.text);
    assert!(enrolled.json()["phone_enrolled_at"].is_string());

    // A correction of the number clears the enrollment and moves the revision.
    let (id, revision) = f.find("Ana").await;
    let changed = common::call(
        &f.app.router,
        "PATCH",
        &format!("/v1/business-units/{}/candidates/{id}", f.org.unit),
        &f.org.owner_token,
        Some(json!({ "phone": "+14155550111" })),
    )
    .await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    assert!(changed.json()["phone_enrolled_at"].is_null());
    assert_eq!(changed.json()["phone_revision"], revision + 1);
    let late = f.enroll_with("Ana", |_| statement(revision)).await;
    assert_problem(&late, 409, "candidate.phone_changed");
}
