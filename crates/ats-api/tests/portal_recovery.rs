//! ATS-002 I3 (ADR 0010 section 5, **Recovery lane**): staff send a recovery code after an
//! identity check, and the candidate redeems it through the handle of the message.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ats_core::ai::Clock;
use ats_core::identity::{CodeMessage, RecordingCodeChannel};
use ats_core::testing;
use axum::Router;
use common::portal::{create_candidate, portal_call, portal_request};
use common::team::{Org, assert_problem, org};
use common::{AuthApp, TestResponse, send};
use jiff::SignedDuration;
use serde_json::{Value, json};

fn next_peer() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    format!("198.52.{}.{}", (n >> 8) & 255, n & 255)
}

struct Fixture {
    app: AuthApp,
    org: Org,
    channel: Arc<RecordingCodeChannel>,
    router: Router,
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
    /// Creates a candidate and returns its ID and `phone_revision`.
    async fn candidate(&self, name: &str, phone: &str) -> (String, i64) {
        let response = create_candidate(
            &self.app,
            &self.org.owner_token,
            self.org.unit,
            json!({ "full_name": name, "phone": phone }),
        )
        .await;
        assert_eq!(response.status, 201, "{}", response.text);
        (
            response.json()["id"].as_str().unwrap().to_owned(),
            response.json()["phone_revision"].as_i64().unwrap(),
        )
    }

    fn statement(&self, revision: i64) -> Value {
        json!({
            "received_via": "phone_call",
            "received_on": self.app.clock.now().to_string()[..10],
            "identity_checked": true, "phone_checked": true, "phone_revision": revision,
        })
    }

    async fn send_recovery(&self, candidate: &str, body: Value) -> TestResponse {
        let response = common::call(
            &self.router,
            "POST",
            &format!(
                "/v1/business-units/{}/candidates/{candidate}/recovery-code",
                self.org.unit
            ),
            &self.org.owner_token,
            Some(body),
        )
        .await;
        self.app.background.idle().await;
        response
    }

    /// `details.received_on` of every audit row of `action`.
    async fn received_on_of(&self, action: &str) -> Vec<String> {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query_scalar(
            "SELECT COALESCE(details->>'received_on', '') FROM audit_logs WHERE action = $1",
        )
        .bind(action)
        .fetch_all(&mut *tx)
        .await
        .unwrap()
    }

    async fn recover(&self, handle: &str, code: &str) -> TestResponse {
        send(
            &self.router,
            portal_request(
                "POST",
                "/v1/portal/codes/recover",
                None,
                Some(&json!({ "handle": handle, "code": code })),
                &next_peer(),
            ),
        )
        .await
    }

    /// The code and the handle of the newest recovery message.
    fn last_recovery(&self) -> (String, String) {
        match &self
            .channel
            .sent()
            .last()
            .expect("a message was sent")
            .message
        {
            CodeMessage::Recovery { code, link } => {
                let (page, handle) = link.split_once('#').expect("a fragment link");
                assert_eq!(
                    page,
                    format!("{}/privacy/{}/recover", common::ORIGIN, self.org.slug)
                );
                (code.clone(), handle.to_owned())
            }
            other => panic!("unexpected message {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_recovery_code_signs_in_one_enrolled_session_and_only_once() {
    let f = fixture().await;
    let (id, revision) = f.candidate("Ana", "+14155550100").await;
    let sent = f.send_recovery(&id, f.statement(revision)).await;
    assert_eq!(sent.status, 202, "{}", sent.text);
    assert_eq!(f.channel.sent().len(), 1);
    let (code, handle) = f.last_recovery();

    let opened = f.recover(&handle, &code).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    assert!(opened.set_cookie().starts_with("__Host-talvoro_portal="));
    assert_eq!(opened.json()["signed_in_with"], "recovery_code");
    // The statement of the send enrolled the phone, so this session can grant.
    assert_eq!(opened.json()["can_grant_consent"], true);
    assert!(opened.json()["candidate"].is_object());

    let again = f.recover(&handle, &code).await;
    assert_eq!(again.status, 422);
    assert_eq!(again.json()["errors"][0]["code"], "code.invalid");
}

/// Reads the notice of the overview and decides on it in the session of `cookie`.
async fn decide(f: &Fixture, cookie: &str, me: &Value, action: &str) -> TestResponse {
    let notice = &me["notices"]["ai_scoring"];
    portal_call(
        &f.router,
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

/// ADR 0010 section 5, **A number that the records of several units hold is a number, not a
/// person**: a recovery session of a shared number reads only its own candidate and never
/// grants, and the answer is the enrollment one, not the sharing one.
#[tokio::test]
async fn a_shared_number_recovery_session_reads_its_record_and_never_grants() {
    let f = fixture().await;
    let berlin = testing::create_business_unit(&f.app.pool, f.org.id, "Berlin").await;
    let (id, revision) = f.candidate("Ana", "+14155550100").await;
    let second = create_candidate(
        &f.app,
        &f.org.owner_token,
        berlin,
        json!({ "full_name": "Bruno", "phone": "+14155550100" }),
    )
    .await;
    assert_eq!(second.status, 201, "{}", second.text);
    f.send_recovery(&id, f.statement(revision)).await;
    let (code, handle) = f.last_recovery();
    let opened = f.recover(&handle, &code).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    // Only the selected candidate's unit is exposed.
    assert_eq!(
        opened.json()["controller"]["business_unit_name"],
        "acme Inc."
    );
    assert!(!opened.text.contains("Berlin"));
    let cookie = opened.portal_cookie();
    let me = opened.json();
    let refused = decide(&f, &cookie, &me, "grant").await;
    assert_problem(&refused, 403, "consent.phone_not_enrolled");
    assert_eq!(
        testing::system_scalar(&f.app.pool, "SELECT count(*)::text FROM privacy_consents")
            .await
            .unwrap(),
        "0",
        "no grant for either record"
    );
    let withdrawn = decide(&f, &cookie, &me, "withdraw").await;
    assert_eq!(withdrawn.status, 200, "{}", withdrawn.text);
}

#[tokio::test]
async fn a_send_needs_the_whole_statement_and_a_current_revision() {
    let f = fixture().await;
    let (id, revision) = f.candidate("Ana", "+14155550100").await;
    for (field, value) in [
        ("identity_checked", json!(false)),
        ("phone_checked", json!(false)),
        ("received_via", json!("telepathy")),
        ("received_on", json!("2999-01-01")),
    ] {
        let mut body = f.statement(revision);
        body[field] = value;
        let response = f.send_recovery(&id, body).await;
        assert_eq!(response.status, 422, "{field}: {}", response.text);
    }
    let stale = f.send_recovery(&id, f.statement(revision + 1)).await;
    assert_eq!(stale.status, 409, "{}", stale.text);
    assert_eq!(
        stale.json()["type"].as_str().unwrap().rsplit(':').next(),
        Some("candidate.phone_changed")
    );
    assert!(
        f.channel.sent().is_empty(),
        "nothing is sent when nothing is recorded"
    );
}

#[tokio::test]
async fn every_failure_of_recover_answers_the_same_422() {
    let f = fixture().await;
    let (id, revision) = f.candidate("Ana", "+14155550100").await;
    f.send_recovery(&id, f.statement(revision)).await;
    let (code, handle) = f.last_recovery();
    let wrong = if code == "000000" { "000001" } else { "000000" };
    let bodies = [
        (handle.clone(), wrong.to_owned()),
        ("not-a-handle".to_owned(), code.clone()),
        ("A".repeat(43), code.clone()),
    ];
    let mut answers = Vec::new();
    for (handle, code) in bodies {
        let response = f.recover(&handle, &code).await;
        assert_eq!(response.status, 422);
        answers.push(response.json()["errors"].clone());
    }
    assert!(answers.windows(2).all(|pair| pair[0] == pair[1]));
    // A flood of unknown handles leaves the live code usable.
    for _ in 0..30 {
        assert_eq!(f.recover(&"B".repeat(43), "123456").await.status, 422);
    }
    // The handle is not a challenge token of `verify`.
    let cross = send(
        &f.router,
        portal_request(
            "POST",
            "/v1/portal/codes/verify",
            None,
            Some(&json!({ "challenge_token": handle, "code": code })),
            &next_peer(),
        ),
    )
    .await;
    assert_eq!(cross.status, 422);
    assert_eq!(f.recover(&handle, &code).await.status, 200);
}

#[tokio::test]
async fn a_replacement_ends_the_earlier_code_once_it_is_sent() {
    let f = fixture().await;
    let (id, revision) = f.candidate("Ana", "+14155550100").await;
    f.send_recovery(&id, f.statement(revision)).await;
    let (first_code, first_handle) = f.last_recovery();
    f.send_recovery(&id, f.statement(revision)).await;
    let (second_code, second_handle) = f.last_recovery();
    assert_ne!(first_handle, second_handle);
    assert_eq!(f.recover(&first_handle, &first_code).await.status, 422);
    assert_eq!(f.recover(&second_handle, &second_code).await.status, 200);
}

#[tokio::test]
async fn a_fourth_code_for_one_number_in_a_day_is_refused() {
    let f = fixture().await;
    let (id, revision) = f.candidate("Ana", "+14155550100").await;
    for _ in 0..3 {
        assert_eq!(
            f.send_recovery(&id, f.statement(revision)).await.status,
            202
        );
    }
    let fourth = f.send_recovery(&id, f.statement(revision)).await;
    assert_eq!(fourth.status, 409, "{}", fourth.text);
    assert_eq!(
        fourth.json()["type"].as_str().unwrap().rsplit(':').next(),
        Some("recovery-unavailable")
    );
    assert_eq!(f.channel.sent().len(), 3);
}

#[tokio::test]
async fn the_twenty_first_send_of_a_user_in_an_hour_is_rate_limited() {
    let f = fixture().await;
    for n in 0..21 {
        let (id, revision) = f
            .candidate(&format!("Person {n}"), &format!("+141555502{n:02}"))
            .await;
        let response = f.send_recovery(&id, f.statement(revision)).await;
        if n < 20 {
            assert_eq!(response.status, 202, "{n}: {}", response.text);
        } else {
            assert_eq!(response.status, 429, "{}", response.text);
        }
    }
    assert_eq!(f.channel.sent().len(), 20);
}

#[tokio::test]
async fn the_audit_rows_of_a_recovery_send_and_an_enrollment_keep_the_date_entered() {
    let f = fixture().await;
    let (id, revision) = f.candidate("Ana", "+14155550100").await;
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
    let mut statement = f.statement(revision);
    statement["received_on"] = json!(entered);

    let enrolled = common::call(
        &f.router,
        "POST",
        &format!(
            "/v1/business-units/{}/candidates/{id}/phone-enrollment",
            f.org.unit
        ),
        &f.org.owner_token,
        Some(statement.clone()),
    )
    .await;
    assert_eq!(enrolled.status, 200, "{}", enrolled.text);
    assert_eq!(
        f.received_on_of("candidate.phone_enrolled").await,
        [entered.as_str()]
    );

    let sent = f.send_recovery(&id, statement).await;
    assert_eq!(sent.status, 202, "{}", sent.text);
    assert_eq!(
        f.received_on_of("portal.recovery_code_sent").await,
        [entered.as_str()]
    );
    // The send enrolls the phone too.
    assert_eq!(
        f.received_on_of("candidate.phone_enrolled").await,
        [entered.as_str(), entered.as_str()]
    );
}
