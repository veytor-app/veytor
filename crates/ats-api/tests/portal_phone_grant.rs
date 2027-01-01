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
            CodeMessage::Code { code, .. } => code.clone(),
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

// ---- Requests that wait for an identity check, and requests staff record (ADR 0010 section 5).

impl Fixture {
    /// A link session of the candidate `id` (an email-link sign-in), its cookie.
    async fn link_session(&self, id: &str) -> String {
        let candidate = ats_core::ids::CandidateId::from_uuid(id.parse().expect("an ID"));
        let (_, token) = common::portal::insert_portal_session(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            candidate,
            "link-evidence@example.org",
            self.app.clock.now(),
        )
        .await;
        token.cookie_value().to_owned()
    }

    async fn staff(&self, method: &str, uri: &str, body: Option<Value>) -> TestResponse {
        common::call(
            &self.app.router,
            method,
            &format!("/v1/business-units/{}{uri}", self.org.unit),
            &self.org.owner_token,
            body,
        )
        .await
    }

    fn today(&self) -> String {
        self.app.clock.now().to_string()[..10].to_owned()
    }

    /// Files a request of `kind` in the phone session `cookie`.
    async fn file(&self, cookie: &str, kind: &str) -> TestResponse {
        portal_call(
            &self.router,
            "POST",
            "/v1/portal/requests",
            cookie,
            Some(json!({ "kind": kind })),
        )
        .await
    }
}

#[tokio::test]
async fn an_export_or_erasure_filed_in_a_phone_session_waits_for_an_identity_check() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    let cookie = f.verify().await.portal_cookie();

    let erasure = f.file(&cookie, "erasure").await;
    assert_eq!(erasure.status, 201, "{}", erasure.text);
    assert_eq!(erasure.json()["status"], "awaiting_identity_check");
    assert!(erasure.json()["due_at"].is_null());
    assert_eq!(erasure.json()["received_via"], "portal");
    // Filing it again names the request that exists.
    let again = f.file(&cookie, "erasure").await;
    assert_eq!(again.status, 200, "{}", again.text);
    assert_eq!(again.json()["id"], erasure.json()["id"]);
    // The candidate still exists: nothing was erased.
    let me = portal_call(&f.router, "GET", "/v1/portal/me", &cookie, None).await;
    assert_eq!(me.status, 200);

    // Staff see it, waiting, with the unit's deadline counted from its creation.
    let waiting = f
        .staff(
            "GET",
            "/privacy-requests?status=awaiting_identity_check",
            None,
        )
        .await;
    assert_eq!(waiting.status, 200, "{}", waiting.text);
    let items = waiting.json()["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1);
    assert!(items[0]["due_at"].is_string());

    // A review is filed as before, and a message is refused for an export or an erasure.
    let message = portal_call(
        &f.router,
        "POST",
        "/v1/portal/requests",
        &cookie,
        Some(json!({ "kind": "export", "message": "hello" })),
    )
    .await;
    assert_eq!(message.status, 422, "{}", message.text);
}

#[tokio::test]
async fn a_link_session_files_a_review_but_downloads_and_erases_directly() {
    let f = fixture().await;
    let created = create_candidate(
        &f.app,
        &f.org.owner_token,
        f.org.unit,
        json!({ "full_name": "Ana", "email": "ana@example.org", "phone": PHONE }),
    )
    .await;
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let link = f.link_session(&id).await;
    let refused = f.file(&link, "export").await;
    assert_eq!(refused.status, 422, "{}", refused.text);
}

#[tokio::test]
async fn staff_release_a_waiting_erasure_only_with_a_current_statement() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    let (candidate, revision) = f.find("Ana").await;
    let cookie = f.verify().await.portal_cookie();
    let filed = f.file(&cookie, "erasure").await;
    let request = filed.json()["id"].as_str().unwrap().to_owned();
    let release = format!("/privacy-requests/{request}/identity-check");

    // The statement is required, and a stale phone revision records nothing.
    let missing = f
        .staff("POST", &release, Some(json!({ "identity_checked": false })))
        .await;
    assert_eq!(missing.status, 422, "{}", missing.text);
    let no_revision = f
        .staff(
            "POST",
            &release,
            Some(json!({ "identity_checked": true, "phone_checked": true })),
        )
        .await;
    assert_eq!(no_revision.status, 422, "{}", no_revision.text);
    let stale = f
        .staff(
            "POST",
            &release,
            Some(json!({
                "identity_checked": true, "phone_checked": true, "phone_revision": revision + 1,
            })),
        )
        .await;
    assert_problem(&stale, 409, "candidate.phone_changed");
    let still = f
        .staff(
            "GET",
            "/privacy-requests?status=awaiting_identity_check",
            None,
        )
        .await;
    assert_eq!(still.json()["items"].as_array().unwrap().len(), 1);

    // Staff cannot erase a request that nobody checked.
    let early = f
        .staff(
            "POST",
            &format!("/candidates/{candidate}/erasure"),
            Some(json!({ "confirm": true })),
        )
        .await;
    assert_eq!(early.status, 409, "{}", early.text);

    let released = f
        .staff(
            "POST",
            &release,
            Some(json!({
                "identity_checked": true, "phone_checked": true, "phone_revision": revision,
                "received_via": "in_person",
            })),
        )
        .await;
    assert_eq!(released.status, 200, "{}", released.text);
    assert_eq!(released.json()["status"], "open");
    assert_eq!(released.json()["identity_confirmed_via"], "staff_check");
    // A second release finds nothing waiting.
    let twice = f
        .staff("POST", &release, Some(json!({ "identity_checked": true })))
        .await;
    assert_eq!(twice.status, 409, "{}", twice.text);
    // The phone was enrolled by the same statement.
    let candidate_page = f
        .staff("GET", &format!("/candidates/{candidate}"), None)
        .await;
    assert!(candidate_page.json()["phone_enrolled_at"].is_string());

    // The erasure now completes the request that exists, with no second request.
    let erased = f
        .staff(
            "POST",
            &format!("/candidates/{candidate}/erasure"),
            Some(json!({ "confirm": true })),
        )
        .await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_eq!(erased.json()["status"], "completed");
    assert_eq!(erased.json()["request_id"].as_str().unwrap(), request);
}

impl Fixture {
    async fn checked_request(&self, filed_by_phone: bool, phone_checked: bool) -> uuid::Uuid {
        let (candidate, revision) = self.find("Ana").await;
        let mut statement = json!({"identity_checked": true});
        if phone_checked {
            statement["phone_checked"] = json!(true);
            statement["phone_revision"] = json!(revision);
        }
        let id = if filed_by_phone {
            let cookie = self.verify().await.portal_cookie();
            let filed = self.file(&cookie, "export").await;
            assert_eq!(filed.status, 201, "{}", filed.text);
            let id = filed.json()["id"].as_str().unwrap().to_owned();
            let released = self
                .staff(
                    "POST",
                    &format!("/privacy-requests/{id}/identity-check"),
                    Some(statement),
                )
                .await;
            assert_eq!(released.status, 200, "{}", released.text);
            id
        } else {
            statement["kind"] = json!("export");
            statement["received_via"] = json!("letter");
            statement["received_on"] = json!(self.today());
            let recorded = self
                .staff(
                    "POST",
                    &format!("/candidates/{candidate}/privacy-requests"),
                    Some(statement),
                )
                .await;
            assert_eq!(recorded.status, 201, "{}", recorded.text);
            recorded.json()["id"].as_str().unwrap().to_owned()
        };
        id.parse().unwrap()
    }

    async fn finish_export(&self, request: uuid::Uuid) -> Value {
        let (candidate, _) = self.find("Ana").await;
        let result = self
            .staff(
                "POST",
                &format!("/candidates/{candidate}/export"),
                Some(json!({"privacy_request_id": request})),
            )
            .await;
        assert_eq!(result.status, 200, "{}", result.text);
        self.request_row(request).await
    }

    async fn request_row(&self, request: uuid::Uuid) -> Value {
        testing::snapshot(&self.app.pool, "privacy_requests")
            .await
            .into_iter()
            .map(|row| serde_json::from_str::<Value>(&row).unwrap())
            .find(|row| row["id"] == json!(request))
            .unwrap()
    }

    async fn eligible(&self, request: uuid::Uuid, at: impl Into<Option<jiff::Timestamp>>) -> bool {
        let (candidate, _) = self.find("Ana").await;
        let mut tx = testing::tenant_tx(&self.app.pool, self.org.id).await;
        let eligible = ats_core::privacy::export::handover_eligible(
            &mut tx,
            self.org.unit,
            ats_core::ids::CandidateId::from_uuid(candidate.parse().unwrap()),
            request,
            at.into(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        eligible
    }

    async fn correct(&self, change: Value) {
        let (candidate, _) = self.find("Ana").await;
        let response = self
            .staff("PATCH", &format!("/candidates/{candidate}"), Some(change))
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
    }
}

fn assert_no_proof(row: &Value) {
    assert_eq!(row["status"], "completed");
    assert!(row["proof_kind"].is_null());
    assert!(row["proof_key_digest"].is_null());
    assert!(row["proof_phone_revision"].is_null());
}

#[tokio::test]
async fn each_staff_handover_requires_its_own_phone_check() {
    for filed_by_phone in [true, false] {
        let f = fixture().await;
        f.candidate(f.org.unit, "Ana").await;
        let (_, revision) = f.find("Ana").await;
        let checked = f.checked_request(filed_by_phone, true).await;
        let first = f.finish_export(checked).await;
        let unchecked = f.checked_request(filed_by_phone, false).await;
        let second = f.finish_export(unchecked).await;
        assert_ne!(checked, unchecked);
        assert_eq!(second["identity_confirmed_via"], "staff_check");
        assert!(second["identity_checked_phone_revision"].is_null());
        assert_no_proof(&second);
        assert_eq!(first["status"], "completed");
        assert_eq!(first["identity_confirmed_via"], "staff_check");
        assert_eq!(first["identity_checked_by"], json!(f.org.owner));
        assert_eq!(first["identity_checked_phone_revision"], revision);
        assert_eq!(first["proof_kind"], "identity_check");
        assert_eq!(first["proof_phone_revision"], revision);
        assert!(first["proof_key_digest"].is_null());
        assert_eq!(f.request_row(checked).await, first);
        let now = f.app.clock.now();
        assert!(f.eligible(checked, now).await);
        assert!(!f.eligible(unchecked, now).await);
        assert!(!f.eligible(uuid::Uuid::new_v4(), now).await);
        f.app.clock.advance(std::time::Duration::from_secs(1));
        assert_eq!(f.finish_export(checked).await, first);
        assert_eq!(f.finish_export(unchecked).await, second);
    }
}

#[tokio::test]
async fn staff_handover_survives_only_an_email_change() {
    for filed_by_phone in [true, false] {
        for phone in [json!("+14155550111"), Value::Null] {
            let f = fixture().await;
            f.candidate(f.org.unit, "Ana").await;
            let checked = f.checked_request(filed_by_phone, true).await;
            let first = f.finish_export(checked).await;
            let stale = f.checked_request(filed_by_phone, true).await;
            f.correct(json!({"email": "ana@example.org"})).await;
            assert_eq!(f.request_row(checked).await, first);
            assert!(f.eligible(checked, f.app.clock.now()).await);
            f.correct(json!({"phone": phone})).await;
            assert_no_proof(&f.request_row(checked).await);
            assert!(!f.eligible(checked, f.app.clock.now()).await);
            let completed = f.finish_export(stale).await;
            assert_no_proof(&completed);
            assert_eq!(
                completed["identity_checked_phone_revision"],
                first["proof_phone_revision"]
            );
            f.correct(json!({"phone": PHONE})).await;
            assert_no_proof(&f.finish_export(checked).await);
            assert_eq!(
                f.request_row(checked).await["completed_at"],
                first["completed_at"]
            );
            assert!(!f.eligible(stale, f.app.clock.now()).await);
        }
    }
}

#[tokio::test]
async fn staff_handover_expires_at_seven_days_even_when_the_sweep_skips_a_lock() {
    use ats_core::privacy::{erasure::Erasure, sweep};
    use jiff::SignedDuration;

    for filed_by_phone in [true, false] {
        let f = fixture().await;
        f.candidate(f.org.unit, "Ana").await;
        let first = f.checked_request(filed_by_phone, true).await;
        let row = f.finish_export(first).await;
        let second = f.checked_request(filed_by_phone, true).await;
        f.finish_export(second).await;
        let pool = &f.app.pool;
        let other = org(&f.app, "other-handover").await;
        let created = create_candidate(
            &f.app,
            &other.owner_token,
            other.unit,
            json!({"full_name":"Bea", "phone": "+14155550122"}),
        )
        .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let other_id = created.json()["id"].as_str().unwrap().to_owned();
        let recorded = common::call(
            &f.app.router,
            "POST",
            &format!(
                "/v1/business-units/{}/candidates/{other_id}/privacy-requests",
                other.unit
            ),
            &other.owner_token,
            Some(json!({"kind":"export", "received_via":"letter",
                "received_on":f.today(), "identity_checked":true, "phone_checked":true,
                "phone_revision":created.json()["phone_revision"]})),
        )
        .await;
        assert_eq!(recorded.status, 201, "{}", recorded.text);
        let other_request = recorded.json()["id"].as_str().unwrap().parse().unwrap();
        let exported = common::call(
            &f.app.router,
            "POST",
            &format!(
                "/v1/business-units/{}/candidates/{other_id}/export",
                other.unit
            ),
            &other.owner_token,
            Some(json!({"privacy_request_id":other_request})),
        )
        .await;
        assert_eq!(exported.status, 200, "{}", exported.text);
        assert!(!f.eligible(other_request, f.app.clock.now()).await);
        f.app.background.idle().await;
        let erasure = Erasure::new(pool.clone(), testing::digest_keys());
        let completed: jiff::Timestamp = row["completed_at"].as_str().unwrap().parse().unwrap();
        let due = completed + SignedDuration::from_hours(168);
        let before = due - SignedDuration::from_micros(1);
        assert!(f.eligible(first, before).await);
        assert!(!f.eligible(first, due).await);
        assert!(
            !sweep::organizations_due(pool, before)
                .await
                .unwrap()
                .contains(&f.org.id)
        );
        sweep::sweep_organization(&erasure, f.org.id, before)
            .await
            .unwrap();
        assert_eq!(f.request_row(first).await, row);
        let mut locked = testing::tenant_tx(pool, f.org.id).await;
        ats_core::repo::privacy_requests::find_for_update(&mut locked, f.org.unit, first)
            .await
            .unwrap()
            .unwrap();
        let organizations = sweep::organizations_due(pool, due).await.unwrap();
        assert!(organizations.contains(&f.org.id));
        assert!(organizations.contains(&other.id));
        sweep::sweep_organization(&erasure, f.org.id, due)
            .await
            .unwrap();
        assert_eq!(f.request_row(first).await, row);
        assert_no_proof(&f.request_row(second).await);
        assert_eq!(
            f.request_row(other_request).await["proof_kind"],
            "identity_check"
        );
        locked.commit().await.unwrap();
        sweep::sweep_organization(&erasure, f.org.id, due)
            .await
            .unwrap();
        assert_no_proof(&f.request_row(first).await);
        assert!(
            !sweep::organizations_due(pool, due)
                .await
                .unwrap()
                .contains(&f.org.id)
        );
    }
}

#[tokio::test]
async fn staff_handover_proof_requires_the_completed_exports_own_check() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    let request = f.checked_request(false, true).await;
    for change in [
        "proof_kind = 'identity_check', proof_phone_revision = identity_checked_phone_revision",
        "proof_kind = 'email', proof_key_digest = decode(repeat('ab', 32), 'hex')",
    ] {
        assert_invalid_proof(&f, request, change).await;
    }
    f.finish_export(request).await;
    for change in [
        "identity_checked_by = NULL, identity_confirmed_via = NULL, identity_checked_phone_revision = NULL",
        "identity_confirmed_via = 'email_link'",
        "identity_checked_phone_revision = NULL",
        "proof_phone_revision = NULL",
        "proof_phone_revision = identity_checked_phone_revision + 1",
        "proof_key_digest = decode(repeat('ab', 32), 'hex')",
        "proof_kind = NULL",
        "kind = 'dispute', completeness = NULL",
    ] {
        assert_invalid_proof(&f, request, change).await;
    }
}

async fn assert_invalid_proof(f: &Fixture, request: uuid::Uuid, change: &str) {
    let mut tx = testing::tenant_tx(&f.app.pool, f.org.id).await;
    let error = testing::try_execute(
        &mut tx,
        &format!("UPDATE privacy_requests SET {change} WHERE organization_id = $1 AND id = $2"),
        f.org.id.as_uuid(),
        request,
    )
    .await
    .unwrap_err();
    assert!(
        error.starts_with("23514") && error.contains("privacy_requests_proof_pair"),
        "{change}: {error}"
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn staff_handover_refuses_a_scheduled_erasure_before_the_sweep() {
    let f = fixture().await;
    let created = create_candidate(
        &f.app,
        &f.org.owner_token,
        f.org.unit,
        json!({"full_name":"Ana", "phone":PHONE, "country_code":"US"}),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let request = f.checked_request(false, true).await;
    let row = f.finish_export(request).await;
    assert!(f.eligible(request, f.app.clock.now()).await);
    let (candidate, _) = f.find("Ana").await;
    let scheduled = f
        .staff(
            "POST",
            &format!("/candidates/{candidate}/erasure"),
            Some(json!({"confirm":true})),
        )
        .await;
    assert_eq!(scheduled.status, 200, "{}", scheduled.text);
    assert_eq!(scheduled.json()["status"], "scheduled");
    assert_eq!(f.request_row(request).await, row);
    assert!(!f.eligible(request, f.app.clock.now()).await);
}

#[tokio::test]
async fn staff_handover_refuses_another_candidate_and_erasure() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    let request = f.checked_request(true, true).await;
    f.finish_export(request).await;
    let mut tx = testing::tenant_tx(&f.app.pool, f.org.id).await;
    testing::try_execute(
        &mut tx,
        "UPDATE privacy_requests SET completed_at = clock_timestamp()
         WHERE organization_id = $1 AND id = $2",
        f.org.id.as_uuid(),
        request,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert!(f.eligible(request, None).await);
    let bea = create_candidate(
        &f.app,
        &f.org.owner_token,
        f.org.unit,
        json!({"full_name":"Bea","phone":"+14155550111"}),
    )
    .await;
    assert_eq!(bea.status, 201, "{}", bea.text);
    let bea =
        ats_core::ids::CandidateId::from_uuid(bea.json()["id"].as_str().unwrap().parse().unwrap());
    let mut tx = testing::tenant_tx(&f.app.pool, f.org.id).await;
    assert!(
        !ats_core::privacy::export::handover_eligible(&mut tx, f.org.unit, bea, request, None)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    let (candidate, _) = f.find("Ana").await;
    let erased = f
        .staff(
            "POST",
            &format!("/candidates/{candidate}/erasure"),
            Some(json!({"confirm":true})),
        )
        .await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_eq!(erased.json()["status"], "completed");
    assert_no_proof(&f.request_row(request).await);
    let mut tx = testing::tenant_tx(&f.app.pool, f.org.id).await;
    let ana = ats_core::ids::CandidateId::from_uuid(candidate.parse().unwrap());
    assert!(
        !ats_core::privacy::export::handover_eligible(&mut tx, f.org.unit, ana, request, None)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_waiting_export_is_handed_over_by_staff_after_the_check() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    let (candidate, _) = f.find("Ana").await;
    let cookie = f.verify().await.portal_cookie();
    let request = f.file(&cookie, "export").await.json()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let export = format!("/candidates/{candidate}/export");
    let early = f
        .staff(
            "POST",
            &export,
            Some(json!({ "privacy_request_id": request })),
        )
        .await;
    assert_eq!(early.status, 409, "{}", early.text);
    // A waiting request of another candidate, even in the same organization, never completes it.
    let bea = create_candidate(
        &f.app,
        &f.org.owner_token,
        f.org.unit,
        json!({ "full_name": "Bea", "phone": "+14155550111" }),
    )
    .await;
    assert_eq!(bea.status, 201, "{}", bea.text);
    let bea = bea.json()["id"].as_str().unwrap().to_owned();
    let other = uuid::Uuid::new_v4();
    let mut tx = testing::tenant_tx(&f.app.pool, f.org.id).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO privacy_requests
                 (id, organization_id, business_unit_id, candidate_id, kind, status,
                  requested_by, created_at, due_at)
             VALUES ('{other}', '{}', '{}', '{bea}', 'export', 'awaiting_identity_check',
                     'candidate', now(), now() + interval '30 days')",
            f.org.id, f.org.unit
        ),
    )
    .await;
    tx.commit().await.unwrap();
    let mismatched = f
        .staff(
            "POST",
            &export,
            Some(json!({ "privacy_request_id": other })),
        )
        .await;
    // A request of another candidate is not found for this one (the route's documented `404`).
    assert_eq!(mismatched.status, 404, "{}", mismatched.text);
    assert_eq!(
        testing::system_scalar(
            &f.app.pool,
            &format!("SELECT status FROM privacy_requests WHERE id = '{other}'")
        )
        .await
        .unwrap(),
        "awaiting_identity_check",
        "the other candidate's request is unchanged"
    );
    let released = f
        .staff(
            "POST",
            &format!("/privacy-requests/{request}/identity-check"),
            Some(json!({ "identity_checked": true })),
        )
        .await;
    assert_eq!(released.status, 200, "{}", released.text);
    let handed = f
        .staff(
            "POST",
            &export,
            Some(json!({ "privacy_request_id": request })),
        )
        .await;
    assert_eq!(handed.status, 200, "{}", handed.text);
    assert_eq!(handed.json()["format"], "talvoro.candidate-export");
    let completed = f
        .staff(
            "GET",
            "/privacy-requests?status=completed&kind=export",
            None,
        )
        .await;
    let items = completed.json()["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1, "{}", completed.text);
    assert_eq!(items[0]["id"].as_str().unwrap(), request);
    // A repeat inside a day is the same download again: the request completes only once.
    let twice = f
        .staff(
            "POST",
            &export,
            Some(json!({ "privacy_request_id": request })),
        )
        .await;
    assert_eq!(twice.status, 200, "{}", twice.text);
    let trail = testing::snapshot(&f.app.pool, "audit_logs").await;
    let written = |action| trail.iter().filter(|row| row.contains(action)).count();
    assert_eq!(written("export.generated"), 1);
    assert_eq!(written("export.redelivered"), 1);
}

#[tokio::test]
async fn the_same_candidate_confirms_a_waiting_request_after_an_email_link_sign_in() {
    let f = fixture().await;
    let created = create_candidate(
        &f.app,
        &f.org.owner_token,
        f.org.unit,
        json!({ "full_name": "Ana", "email": "ana@example.org", "phone": PHONE }),
    )
    .await;
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let phone = f.verify().await.portal_cookie();
    let export = f.file(&phone, "export").await.json()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let erasure = f.file(&phone, "erasure").await.json()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // A phone session confirms nothing.
    let refused = portal_call(
        &f.router,
        "POST",
        &format!("/v1/portal/requests/{export}/confirm"),
        &phone,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_problem(&refused, 403, "identity-check-required");

    let link = f.link_session(&id).await;
    let unconfirmed = portal_call(
        &f.router,
        "POST",
        &format!("/v1/portal/requests/{export}/confirm"),
        &link,
        Some(json!({ "confirm": false })),
    )
    .await;
    assert_eq!(unconfirmed.status, 422, "{}", unconfirmed.text);
    let downloaded = portal_call(
        &f.router,
        "POST",
        &format!("/v1/portal/requests/{export}/confirm"),
        &link,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(downloaded.status, 200, "{}", downloaded.text);
    assert_eq!(downloaded.json()["format"], "talvoro.candidate-export");
    let twice = portal_call(
        &f.router,
        "POST",
        &format!("/v1/portal/requests/{export}/confirm"),
        &link,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(
        twice.status, 200,
        "an interrupted download is repeated: {}",
        twice.text
    );

    // An erasure runs under the 15-minute rule.
    f.app.clock.advance(std::time::Duration::from_secs(16 * 60));
    let stale = portal_call(
        &f.router,
        "POST",
        &format!("/v1/portal/requests/{erasure}/confirm"),
        &link,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_problem(&stale, 403, "recent-sign-in-required");
    let fresh = f.link_session(&id).await;
    let erased = portal_call(
        &f.router,
        "POST",
        &format!("/v1/portal/requests/{erasure}/confirm"),
        &fresh,
        Some(json!({ "confirm": true })),
    )
    .await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_eq!(erased.json()["status"], "completed");
    assert_eq!(erased.json()["request_id"].as_str().unwrap(), erasure);
}

#[tokio::test]
async fn staff_record_a_request_that_arrived_outside_the_portal() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana").await;
    let (candidate, revision) = f.find("Ana").await;
    let record = format!("/candidates/{candidate}/privacy-requests");
    let statement = |kind: &str| {
        json!({
            "kind": kind, "received_via": "letter", "received_on": f.today(),
            "identity_checked": true,
        })
    };
    let mut unchecked = statement("export");
    unchecked["identity_checked"] = json!(false);
    assert_eq!(f.staff("POST", &record, Some(unchecked)).await.status, 422);
    let mut future = statement("export");
    future["received_on"] = json!("2999-01-01");
    assert_eq!(f.staff("POST", &record, Some(future)).await.status, 422);
    let mut stale = statement("erasure");
    stale["phone_checked"] = json!(true);
    stale["phone_revision"] = json!(revision + 1);
    assert_problem(
        &f.staff("POST", &record, Some(stale)).await,
        409,
        "candidate.phone_changed",
    );

    let recorded = f.staff("POST", &record, Some(statement("erasure"))).await;
    assert_eq!(recorded.status, 201, "{}", recorded.text);
    assert_eq!(recorded.json()["status"], "open");
    assert_eq!(recorded.json()["requested_by"], "staff");
    assert_eq!(recorded.json()["received_via"], "letter");
    // One erasure request exists per candidate.
    let second = f.staff("POST", &record, Some(statement("erasure"))).await;
    assert_eq!(second.status, 409, "{}", second.text);

    // A phone session reads how it arrived, never its text.
    let cookie = f.verify().await.portal_cookie();
    let me = portal_call(&f.router, "GET", "/v1/portal/me", &cookie, None).await;
    let requests = me.json()["requests"].as_array().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["received_via"], "letter");
    assert!(requests[0]["due_at"].is_null());

    // The staff erasure completes it.
    let erased = f
        .staff(
            "POST",
            &format!("/candidates/{candidate}/erasure"),
            Some(json!({ "confirm": true })),
        )
        .await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_eq!(
        erased.json()["request_id"],
        recorded.json()["id"],
        "the recorded request is the one that completes"
    );
}

/// The Board decision of 2026-12-16: a phone session reads `expires_at` as `null` in every
/// response, while an email-link session shows the stored date of the same consent.
#[tokio::test]
async fn a_phone_session_never_reads_a_consent_expiry_but_a_link_session_does() {
    let f = fixture().await;
    // The candidate holds an email too, so a link session can be opened for it.
    let created = create_candidate(
        &f.app,
        &f.org.owner_token,
        f.org.unit,
        json!({ "full_name": "Ana", "email": "ana@example.com", "phone": PHONE }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    f.enroll("Ana").await;
    let signed_in = f.verify().await;
    let cookie = signed_in.portal_cookie();
    let me = signed_in.json();
    let notice = &me["notices"]["talent_pool"];
    let granted = portal_call(
        &f.router,
        "PUT",
        "/v1/portal/consents/talent_pool",
        &cookie,
        Some(json!({
            "action": "grant",
            "notice_version": notice["version"],
            "notice_sha256": notice["sha256"],
        })),
    )
    .await;
    assert_eq!(granted.status, 200, "{}", granted.text);
    assert!(granted.json()["expires_at"].is_null(), "{}", granted.text);
    assert!(
        granted.json()["receipt"]["expires_at"].is_null(),
        "{}",
        granted.text
    );
    let after = portal_call(&f.router, "GET", "/v1/portal/me", &cookie, None).await;
    assert_eq!(after.json()["consents"]["talent_pool"]["status"], "active");
    assert!(
        after.json()["consents"]["talent_pool"]["expires_at"].is_null(),
        "{}",
        after.text
    );

    // The ledger stores the date: an email-link session of the same candidate shows it.
    let (raw, _) = f.find("Ana").await;
    let candidate = ats_core::ids::CandidateId::from_uuid(uuid::Uuid::parse_str(&raw).unwrap());
    let (_, token) = common::portal::insert_portal_session(
        &f.app.pool,
        f.org.id,
        f.org.unit,
        candidate,
        "expiry@ats.veytor.test",
        f.app.clock.now(),
    )
    .await;
    let link = portal_call(
        &f.router,
        "GET",
        "/v1/portal/me",
        token.cookie_value(),
        None,
    )
    .await;
    assert_eq!(link.status, 200, "{}", link.text);
    assert!(
        link.json()["consents"]["talent_pool"]["expires_at"].is_string(),
        "{}",
        link.text
    );
}
