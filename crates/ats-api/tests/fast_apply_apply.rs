//! ATS-005 S2: the public application and "Send a new code" operations
//! (career-site-and-fast-apply §7.6), over HTTP.

mod common;
#[path = "common/fast_apply.rs"]
mod support;

use std::sync::Arc;

use ats_core::ai::Clock;
use ats_core::auth::OrgRole;
use ats_core::candidates::{CandidateDraft, ValidationContext, validate};
use ats_core::country_packs::CountryCode;
use ats_core::email::{BoxFuture, EmailError, EmailSender, OutboundEmail, SentEmail};
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::fast_apply::delivery::ConfirmationMail;
use ats_core::fast_apply::upload::{Admission, Limits, UPLOAD_WAIT};
use ats_core::identity::CodeMessage;
use ats_core::ids::{BusinessUnitId, CandidateId};
use ats_core::privacy::erasure::Erasure;
use ats_core::privacy::sweep::{SweepReport, sweep_organization};
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};

use common::{ORIGIN, PEER, TestResponse, call, from_peer, send};
use support::*;

#[tokio::test]
async fn an_email_application_is_stored_and_touches_no_candidate() {
    let f = fixture().await;
    let response = f.apply(&f.input().await).await;

    assert_eq!(response.status, 202, "{}", response.text);
    assert_eq!(response.headers["cache-control"], "no-store");
    let body = response.json();
    assert_eq!(body["reference"].as_str().unwrap().len(), 9);
    assert_eq!(body["confirmation_token"], Value::Null);
    assert_eq!(body["challenge_token"], Value::Null);
    assert_eq!(f.count("application_submissions").await, 1);
    assert_eq!(f.count("confirmation_email_outbox").await, 1);
    assert_eq!(f.count("upload_orphans").await, 0);
    assert_eq!(f.count("candidates").await, 0);
    assert_eq!(f.count("applications").await, 0);
}

#[tokio::test]
async fn a_phone_application_sends_a_code_and_can_ask_for_another() {
    let f = fixture().await;
    let mut input = f.input().await;
    input.as_object_mut().unwrap().remove("email");
    input["phone"] = json!("+14155550123");

    let response = f.apply(&input).await;
    f.app.background.idle().await;
    assert_eq!(response.status, 202, "{}", response.text);
    let body = response.json();
    assert!(body["challenge_token"].is_string());
    assert_eq!(f.channel.sent().len(), 1);

    let again = |token: Value| {
        let request = common::session_request(
            "POST",
            "/v1/public/organizations/acme/application-codes",
            None,
            Some(&json!({ "confirmation_token": token })),
        );
        send(&f.router, request)
    };
    let known = again(body["confirmation_token"].clone()).await;
    let unknown = again(json!("nobody")).await;
    f.app.background.idle().await;
    for response in [&known, &unknown] {
        assert_eq!(response.status, 202, "{}", response.text);
        assert!(response.json()["challenge_token"].is_string());
    }
    assert!(f.channel.sent().len() <= 2);
}

#[tokio::test]
async fn a_honeypot_gets_the_same_answer_and_stores_nothing() {
    let f = fixture().await;
    let mut input = f.input().await;
    input["website"] = json!("https://spam.example");

    let response = f.apply(&input).await;

    assert_eq!(response.status, 202, "{}", response.text);
    assert_eq!(response.json()["reference"].as_str().unwrap().len(), 9);
    assert_eq!(f.count("application_submissions").await, 0);
    assert_eq!(f.count("upload_orphans").await, 0);
}

#[tokio::test]
async fn the_page_url_attribution_reaches_the_submission() {
    let f = fixture().await;
    let create = format!(
        "/v1/business-units/{}/jobs/{}/referral-links",
        f.unit, f.job
    );
    let link = call(&f.router, "POST", &create, &f.owner, None)
        .await
        .json();
    let (_, code) = link["url"].as_str().unwrap().split_once("?ref=").unwrap();
    let mut input = f.input().await;
    input["referral_code"] = json!(code);
    input["utm_source"] = json!("job_feed");

    let response = f.apply(&input).await;

    assert_eq!(response.status, 202, "{}", response.text);
    let mut tx = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let stored: (String, Option<uuid::Uuid>) =
        sqlx::query_as("SELECT source, referral_link_id FROM application_submissions")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(stored.0, "referral");
    assert_eq!(
        stored.1.map(|id| id.to_string()).as_deref(),
        link["id"].as_str()
    );
}

#[tokio::test]
async fn a_refused_application_stores_nothing() {
    let f = fixture().await;
    let good = f.input().await;

    let mut neither = good.clone();
    neither.as_object_mut().unwrap().remove("email");
    assert_field(&f.apply(&neither).await, "contact.required");

    let executable = f.apply_from(&good, b"MZ\x90\x00 not a resume", PEER).await;
    assert_eq!(executable.status, 422, "{}", executable.text);
    assert!(executable.text.contains("unsupported-file"));

    let mut huge = PDF.to_vec();
    huge.resize(10 * 1024 * 1024 + 1, b' ');
    let large = f.apply_from(&good, &huge, PEER).await;
    assert_eq!(large.status, 422, "{}", large.text);
    assert!(large.text.contains("unsupported-file"), "{}", large.text);
    assert!(large.text.contains("10 MiB"), "{}", large.text);

    let mut stale = good.clone();
    stale["privacy_notice"]["sha256"] = json!("0".repeat(64));
    let notice = f.apply(&stale).await;
    assert_eq!(notice.status, 409, "{}", notice.text);
    assert!(notice.text.contains("notice-changed"));

    let mut old = good.clone();
    old["form_revision"] = json!("0".repeat(64));
    let changed = f.apply(&old).await;
    assert_eq!(changed.status, 409, "{}", changed.text);
    assert!(changed.text.contains("form-changed"));

    assert_eq!(f.count("application_submissions").await, 0);
}

#[tokio::test]
async fn the_address_limit_answers_before_the_body_is_read() {
    let f = fixture().await;
    let send_garbage = || {
        let request = Request::post(format!(
            "/v1/public/organizations/acme/jobs/{}/applications",
            f.job
        ))
        .header("origin", ORIGIN)
        .body(Body::from("not multipart"))
        .unwrap();
        send(&f.router, from_peer(request, "203.0.113.9"))
    };
    for _ in 0..10 {
        assert_eq!(send_garbage().await.status, 415);
    }
    let limited = send_garbage().await;
    assert_eq!(limited.status, 429, "{}", limited.text);
    assert!(limited.headers.contains_key("retry-after"));
}

#[tokio::test]
async fn an_application_without_the_public_origin_is_refused() {
    let f = fixture().await;
    let request = Request::post(format!(
        "/v1/public/organizations/acme/jobs/{}/applications",
        f.job
    ))
    .header("origin", "https://elsewhere.example")
    .body(Body::empty())
    .unwrap();
    assert_eq!(send(&f.router, from_peer(request, PEER)).await.status, 403);
}

#[tokio::test]
async fn another_organizations_job_is_not_found_under_this_slug() {
    let f = fixture().await;
    testing::create_organization(&f.app.pool, "globex").await;
    let input = f.input().await;
    let body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"application\"\r\n\r\n{input}\r\n--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"resume\"; filename=\"cv.pdf\"\r\n\r\n%PDF-1.7\r\n--{BOUNDARY}--\r\n"
    );
    let request = Request::post(format!(
        "/v1/public/organizations/globex/jobs/{}/applications",
        f.job
    ))
    .header("origin", ORIGIN)
    .header(
        "content-type",
        format!("multipart/form-data; boundary={BOUNDARY}"),
    )
    .body(Body::from(body))
    .unwrap();

    let response = send(&f.router, from_peer(request, PEER)).await;

    assert_eq!(response.status, 404, "{}", response.text);
    assert_eq!(f.count("application_submissions").await, 0);
    assert_eq!(f.count("upload_orphans").await, 0);
}

impl Fixture {
    async fn portal(
        &self,
        method: &str,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> TestResponse {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("origin", ORIGIN);
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        let request = match body {
            Some(body) => request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        send(&self.router, from_peer(request, PEER)).await
    }
}

#[tokio::test]
async fn an_email_application_is_confirmed_through_its_link_and_signed_out() {
    let f = fixture().await;
    assert_eq!(f.apply(&f.input().await).await.status, 202);

    let opened = f
        .portal(
            "POST",
            "/v1/portal/application-confirmations",
            Some("__Host-talvoro_confirmation=left-by-someone-else"),
            Some(json!({ "token": f.queued_token().await })),
        )
        .await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    opened.assert_sets_and_clears_old("confirmation");
    let set = opened.headers["set-cookie"].to_str().unwrap();
    assert!(set.starts_with("__Host-veytor_confirmation="), "{set}");
    let cookie = set.split(';').next().unwrap().to_owned();
    assert_eq!(f.count("candidates").await, 0);

    let submissions = "/v1/portal/application-submissions";
    let listed = f.portal("GET", submissions, Some(&cookie), None).await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    let listed = listed.json();
    let id = listed["items"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(listed["linked_submission_id"], json!(id));
    assert_eq!(listed["items"][0]["document"]["file_name"], "cv.pdf");
    assert!(!listed.to_string().contains("disqualifying"));

    let confirmation = format!("{submissions}/{id}/confirmation");
    let confirmed = f.portal("POST", &confirmation, Some(&cookie), None).await;
    assert_eq!(confirmed.status, 200, "{}", confirmed.text);
    assert_eq!(confirmed.json()["consent"], "none_ticked");
    assert_eq!(f.count("candidates").await, 1);
    assert_eq!(f.count("applications").await, 1);
    let again = f.portal("POST", &confirmation, Some(&cookie), None).await;
    assert_eq!(again.json(), confirmed.json());

    let signed_out = f
        .portal("DELETE", "/v1/portal/sessions/current", Some(&cookie), None)
        .await;
    assert_eq!(signed_out.status, 204);
    // Sign-out clears both cookies under the new names and under the 1.0.0 names.
    let mut cleared: Vec<&str> = signed_out
        .headers
        .get_all("set-cookie")
        .iter()
        .map(|value| {
            let set = value.to_str().unwrap();
            assert!(set.contains("Max-Age=0"), "{set}");
            set.split('=').next().unwrap()
        })
        .collect();
    cleared.sort_unstable();
    assert_eq!(
        cleared,
        [
            "__Host-talvoro_confirmation",
            "__Host-talvoro_portal",
            "__Host-veytor_confirmation",
            "__Host-veytor_portal",
        ]
    );
    for (method, path) in [("GET", submissions), ("POST", confirmation.as_str())] {
        let replayed = f.portal(method, path, Some(&cookie), None).await;
        assert_eq!(replayed.status, 401, "{}", replayed.text);
    }
}

#[tokio::test]
async fn a_phone_application_is_confirmed_by_its_code_without_a_portal_cookie() {
    let f = fixture().await;
    let mut input = f.input().await;
    input.as_object_mut().unwrap().remove("email");
    input["phone"] = json!("+14155550123");
    let applied = f.apply(&input).await;
    f.app.background.idle().await;
    assert_eq!(applied.status, 202, "{}", applied.text);
    let code = match &f.channel.sent()[0].message {
        CodeMessage::Code { code, .. } => code.clone(),
        other => panic!("unexpected message {other:?}"),
    };
    let proof = json!({
        "challenge_token": applied.json()["challenge_token"],
        "code": code,
    });

    let confirmed = f
        .portal("POST", "/v1/portal/codes/verify", None, Some(proof.clone()))
        .await;

    assert_eq!(confirmed.status, 200, "{}", confirmed.text);
    assert_eq!(confirmed.json()["consent"], "none_ticked");
    assert!(!confirmed.headers.contains_key("set-cookie"));
    assert_eq!(f.count("candidates").await, 1);
    assert_eq!(f.count("applications").await, 1);
    let replayed = f
        .portal("POST", "/v1/portal/codes/verify", None, Some(proof))
        .await;
    assert_eq!(replayed.status, 422, "{}", replayed.text);
    assert!(replayed.text.contains("code.invalid"), "{}", replayed.text);
}

const ERASURES: &str = "/v1/privacy/application-submission-erasures";

impl Fixture {
    async fn user(&self, email: &str, role: OrgRole) -> (ats_core::ids::UserId, String) {
        let user = testing::insert_user(&self.app.pool, self.organization, email, role, None).await;
        let token = common::session_for(&self.app.pool, self.organization, user).await;
        (user, token)
    }

    async fn erase(&self, token: &str, body: Value) -> TestResponse {
        call(&self.router, "POST", ERASURES, token, Some(body)).await
    }
}

fn erasure_of(email: &str) -> Value {
    json!({ "email": email, "identity_checked": true })
}

#[tokio::test]
async fn staff_erase_only_the_unconfirmed_submissions_of_the_email_they_name() {
    let f = fixture_with_network().await;
    assert_eq!(f.apply(&f.input().await).await.status, 202);
    let mut other = f.input().await;
    other["email"] = json!("other@example.com");
    assert_eq!(f.apply(&other).await.status, 202);
    let (_, admin) = f.user("admin@acme.example.com", OrgRole::Admin).await;
    let (_, member) = f.user("member@acme.example.com", OrgRole::Member).await;

    let denied = f.erase(&member, erasure_of("kate@example.com")).await;
    assert_eq!(denied.status, 403, "{}", denied.text);
    for body in [
        json!({ "email": "kate@example.com", "identity_checked": false }),
        json!({ "email": "kate@example.com" }),
        json!({ "identity_checked": true }),
        json!({ "email": "kate@example.com", "identity_checked": true, "phone": "+5511999990000" }),
    ] {
        let refused = f.erase(&admin, body.clone()).await;
        assert_eq!(refused.status, 422, "{body}: {}", refused.text);
    }
    assert_eq!(f.count("application_submissions").await, 2);
    assert_eq!(f.count("intake_network_marks").await, 2);
    assert_eq!(f.count("object_deletions").await, 0);

    let erased = f.erase(&admin, erasure_of(" Kate@Example.com ")).await;

    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_eq!(erased.json(), json!({ "deleted": 1 }));
    assert_eq!(f.count("application_submissions").await, 1);
    assert_eq!(f.count("intake_network_marks").await, 1);
    assert_eq!(f.count("confirmation_email_outbox").await, 1);
    assert_eq!(f.count("portal_links").await, 1);
    assert_eq!(f.count("object_deletions").await, 1);
    let audit = testing::snapshot(&f.app.pool, "audit_logs").await;
    let row = audit
        .iter()
        .find(|row| row.contains("application.submissions_erased"))
        .expect("audit row");
    assert!(!row.contains("kate@example.com"), "{row}");
}

#[tokio::test]
async fn a_sign_out_while_an_erasure_waits_for_a_submission_leaves_everything() {
    let f = fixture().await;
    assert_eq!(f.apply(&f.input().await).await.status, 202);
    let (_, admin) = f.user("admin@acme.example.com", OrgRole::Admin).await;
    // A confirmation email attempt holds the submission.
    let mut holder = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *holder)
        .await
        .unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM application_submissions FOR UPDATE")
        .execute(&mut *holder)
        .await
        .unwrap();

    let (router, token) = (f.router.clone(), admin.clone());
    let erasure = tokio::spawn(async move {
        call(
            &router,
            "POST",
            ERASURES,
            &token,
            Some(erasure_of("kate@example.com")),
        )
        .await
    });
    testing::until_waiters_on(&f.app.pool, pid, 1).await;
    let signed_out = common::sign_out(&f.router, Some(&admin), Some(ORIGIN)).await;
    assert!(signed_out.status.is_success(), "{}", signed_out.text);
    holder.commit().await.unwrap();

    let response = erasure.await.unwrap();
    assert_eq!(response.status, 401, "{}", response.text);
    assert_eq!(f.count("application_submissions").await, 1);
    assert_eq!(f.count("object_deletions").await, 0);
}

/// A transaction holding the lock of `sql`, and its backend's pid.
async fn lock(f: &Fixture, sql: &str) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let mut tx = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query(sql).execute(&mut *tx).await.unwrap();
    (tx, pid)
}

impl Fixture {
    fn spawn_call(
        &self,
        method: &'static str,
        path: String,
        token: &str,
        body: Value,
    ) -> tokio::task::JoinHandle<TestResponse> {
        let (router, token) = (self.router.clone(), token.to_owned());
        tokio::spawn(async move { call(&router, method, &path, &token, Some(body)).await })
    }

    fn spawn_erasure(&self, token: &str) -> tokio::task::JoinHandle<TestResponse> {
        self.spawn_call(
            "POST",
            ERASURES.to_owned(),
            token,
            erasure_of("kate@example.com"),
        )
    }

    fn spawn_demotion(&self, user: ats_core::ids::UserId) -> tokio::task::JoinHandle<TestResponse> {
        self.spawn_call(
            "PATCH",
            format!("/v1/users/{user}"),
            &self.owner,
            json!({ "org_role": "member" }),
        )
    }

    async fn assert_nothing_erased(&self) {
        assert_eq!(self.count("application_submissions").await, 1);
        assert_eq!(self.count("confirmation_email_outbox").await, 1);
        assert_eq!(self.count("portal_links").await, 1);
        assert_eq!(self.count("object_deletions").await, 0);
    }
}

const HOLD_SUBMISSIONS: &str = "SELECT id FROM application_submissions FOR UPDATE";

#[tokio::test]
async fn a_role_removed_while_an_erasure_waits_forbids_it() {
    let f = fixture().await;
    assert_eq!(f.apply(&f.input().await).await.status, 202);
    let (user, admin) = f.user("admin@acme.example.com", OrgRole::Admin).await;
    let (holder, pid) = lock(&f, HOLD_SUBMISSIONS).await;

    let erasure = f.spawn_erasure(&admin);
    testing::until_waiters_on(&f.app.pool, pid, 1).await;
    let demoted = f.spawn_demotion(user).await.unwrap();
    assert_eq!(demoted.status, 200, "{}", demoted.text);
    holder.commit().await.unwrap();

    let response = erasure.await.unwrap();
    assert_eq!(response.status, 403, "{}", response.text);
    f.assert_nothing_erased().await;
}

#[tokio::test]
async fn a_role_change_waits_for_an_erasure_in_its_final_phase() {
    let f = fixture().await;
    assert_eq!(f.apply(&f.input().await).await.status, 202);
    let (user, admin) = f.user("admin@acme.example.com", OrgRole::Admin).await;
    // The final phase takes the user's authorization lock, then the organization's row.
    let (holder, pid) = lock(&f, "SELECT id FROM organizations FOR UPDATE").await;

    let erasure = f.spawn_erasure(&admin);
    testing::until_waiters_on(&f.app.pool, pid, 1).await;
    let demotion = f.spawn_demotion(user);
    testing::until_waiters_on(&f.app.pool, pid, 2).await;
    holder.commit().await.unwrap();

    let erased = erasure.await.unwrap();
    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_eq!(erased.json(), json!({ "deleted": 1 }));
    let demoted = demotion.await.unwrap();
    assert_eq!(demoted.status, 200, "{}", demoted.text);
}

#[tokio::test]
async fn a_session_that_expires_while_an_erasure_waits_erases_nothing() {
    for held in [HOLD_SUBMISSIONS, "SELECT id FROM organizations FOR UPDATE"] {
        let f = fixture().await;
        assert_eq!(f.apply(&f.input().await).await.status, 202);
        let (_, admin) = f.user("admin@acme.example.com", OrgRole::Admin).await;
        let (holder, pid) = lock(&f, held).await;

        let erasure = f.spawn_erasure(&admin);
        testing::until_waiters_on(&f.app.pool, pid, 1).await;
        f.app
            .clock
            .advance(std::time::Duration::from_secs(400 * 24 * 3600));
        holder.commit().await.unwrap();

        let response = erasure.await.unwrap();
        assert_eq!(response.status, 401, "{held}: {}", response.text);
        f.assert_nothing_erased().await;
    }
}

/// A provider that holds each send until the test releases it, and counts them.
struct Barrier {
    entered: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
}

impl EmailSender for Barrier {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            self.entered.add_permits(1);
            self.release.acquire().await.unwrap().forget();
            Ok(SentEmail {
                message_id: email.message_id().unwrap_or_default().to_owned(),
            })
        })
    }
}

fn mail_worker(f: &Fixture) -> (ConfirmationMail, Arc<Barrier>) {
    let sender = Arc::new(Barrier {
        entered: tokio::sync::Semaphore::new(0),
        release: tokio::sync::Semaphore::new(0),
    });
    let mail = ConfirmationMail::new(
        f.app.pool.clone(),
        testing::digest_keys(),
        sender.clone(),
        ORIGIN.to_owned(),
        f.app.clock.clone(),
        std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(600),
    );
    (mail, sender)
}

#[tokio::test]
async fn an_erasure_waits_for_the_email_being_sent_and_then_retires_its_link() {
    let f = fixture().await;
    assert_eq!(f.apply(&f.input().await).await.status, 202);
    let (_, admin) = f.user("admin@acme.example.com", OrgRole::Admin).await;
    let (mail, sender) = mail_worker(&f);
    let attempt = tokio::spawn(async move { mail.drain().await });
    sender.entered.acquire().await.unwrap().forget();
    let worker: i32 = sqlx::query_scalar(
        "SELECT pid FROM pg_stat_activity
         WHERE datname = current_database() AND state = 'idle in transaction'",
    )
    .fetch_one(&f.app.pool)
    .await
    .unwrap();

    let erasure = f.spawn_erasure(&admin);
    testing::until_waiters_on(&f.app.pool, worker, 1).await;
    assert_eq!(f.count("application_submissions").await, 1);
    sender.release.add_permits(1);

    assert_eq!(attempt.await.unwrap().unwrap(), 1);
    let erased = erasure.await.unwrap();
    assert_eq!(erased.json(), json!({ "deleted": 1 }), "{}", erased.text);
    assert_eq!(f.count("confirmation_email_outbox").await, 0);
    assert_eq!(f.count("portal_links").await, 0);
}

#[tokio::test]
async fn an_erasure_before_the_send_leaves_nothing_to_send() {
    let f = fixture().await;
    assert_eq!(f.apply(&f.input().await).await.status, 202);
    let (_, admin) = f.user("admin@acme.example.com", OrgRole::Admin).await;
    let erased = f.erase(&admin, erasure_of("kate@example.com")).await;
    assert_eq!(erased.json(), json!({ "deleted": 1 }), "{}", erased.text);

    let (mail, sender) = mail_worker(&f);

    assert_eq!(mail.drain().await.unwrap(), 0);
    assert_eq!(sender.entered.available_permits(), 0);
}

/// ADR 0014 A5: the permit is held through the final intake transaction, and an upload over
/// the cap is refused before it writes anything.
#[tokio::test]
async fn an_upload_over_the_cap_is_refused_before_it_stores_while_others_are_served() {
    let f = fixture_built(ats_core::extensions::Extensions::community(), |state| {
        state
            .with_upload_limits(Limits {
                per_organization: 1,
                total: 2,
            })
            .with_lock_timeout(std::time::Duration::from_secs(60))
    })
    .await;
    let input = f.input().await;
    // Intake shares the job's row in its final transaction, after the file is stored.
    let (holder, pid) = lock(&f, "SELECT id FROM jobs FOR UPDATE").await;
    let stalled = {
        let (router, request) = (f.router.clone(), f.request(&input, PDF, PEER));
        tokio::spawn(async move { send(&router, request).await })
    };
    testing::until_waiters_on(&f.app.pool, pid, 1).await;
    let stored = f.count("upload_orphans").await;

    let refused = f.apply(&input).await;

    assert_eq!(refused.status, 503, "{}", refused.text);
    assert!(
        refused.text.contains("service-unavailable"),
        "{}",
        refused.text
    );
    assert_eq!(f.count("upload_orphans").await, stored);
    let ceiling = "/v1/privacy/confirmation-emails";
    assert_eq!(f.staff("GET", ceiling, None).await.status, 200);

    // A client that goes away neither cancels the work nor frees its place (ADR 0014 A5).
    stalled.abort();
    assert!(stalled.await.is_err_and(|error| error.is_cancelled()));
    assert_eq!(f.apply(&input).await.status, 503);
    holder.commit().await.unwrap();
    // The abandoned work commits, and only then is the place free.
    until_count(&f, "application_submissions", 1).await;
    assert_eq!(f.apply(&input).await.status, 202);
}

/// A first application stalled in its final transaction, under the default limits.
struct Held {
    f: Fixture,
    admission: Arc<Admission>,
    input: Value,
    holder: sqlx::Transaction<'static, sqlx::Postgres>,
    first: tokio::task::JoinHandle<TestResponse>,
}

async fn held() -> Held {
    let mut admission = None;
    let f = fixture_built(ats_core::extensions::Extensions::community(), |state| {
        admission = Some(state.upload_admission());
        state.with_lock_timeout(std::time::Duration::from_secs(60))
    })
    .await;
    let input = f.input().await;
    let (holder, pid) = lock(&f, "SELECT id FROM jobs FOR UPDATE").await;
    let first = f.spawn_apply(&input, PEER);
    testing::until_waiters_on(&f.app.pool, pid, 1).await;
    Held {
        admission: admission.expect("the fixture configures the state"),
        f,
        input,
        holder,
        first,
    }
}

impl Held {
    /// A second application of the organization, once it waits for the upload permit.
    async fn second(&self) -> tokio::task::JoinHandle<TestResponse> {
        let second = self.f.spawn_apply(&self.input, PEER);
        while self.admission.waiting() == 0 && !second.is_finished() {
            tokio::task::yield_now().await;
        }
        second
    }
}

#[tokio::test]
async fn a_second_application_waits_for_the_first_without_a_connection() {
    let held = held().await;
    // The lock holder and the first application use one connection each. One more stays free,
    // so a second application that kept it while it waits would starve the unrelated request.
    let pool = &held.f.app.pool;
    let mut taken = Vec::new();
    for _ in 3..pool.options().get_max_connections() {
        taken.push(pool.acquire().await.unwrap());
    }
    let second = held.second().await;

    let ceiling = "/v1/privacy/confirmation-emails";
    assert_eq!(held.f.staff("GET", ceiling, None).await.status, 200);
    assert!(!second.is_finished(), "the second application did not wait");
    drop(taken);
    held.holder.commit().await.unwrap();

    assert_eq!(held.first.await.unwrap().status, 202);
    let second = second.await.unwrap();
    assert_eq!(second.status, 202, "{}", second.text);
    assert_eq!(held.f.count("application_submissions").await, 2);
}

#[tokio::test]
async fn an_application_whose_wait_ends_stores_nothing() {
    let held = held().await;
    let orphans = held.f.count("upload_orphans").await;
    let files = stored_files(held.f._files.path());
    let started = tokio::time::Instant::now();
    let second = held.second().await;

    // The paused clock runs to the end of the wait.
    tokio::time::pause();
    let refused = second.await.unwrap();
    assert!(started.elapsed() >= UPLOAD_WAIT);
    tokio::time::resume();

    assert_eq!(refused.status, 503, "{}", refused.text);
    assert_eq!(held.f.count("upload_orphans").await, orphans);
    assert_eq!(stored_files(held.f._files.path()), files);
    held.holder.commit().await.unwrap();
    assert_eq!(held.first.await.unwrap().status, 202);
}

#[tokio::test]
async fn a_client_that_leaves_while_it_waits_uploads_nothing() {
    let held = held().await;
    let files = stored_files(held.f._files.path());
    let second = held.second().await;

    second.abort();
    assert!(second.await.is_err_and(|error| error.is_cancelled()));

    assert_eq!(held.admission.waiting(), 0);
    held.holder.commit().await.unwrap();
    assert_eq!(held.first.await.unwrap().status, 202);
    assert_eq!(held.f.count("application_submissions").await, 1);
    assert_eq!(stored_files(held.f._files.path()), files);
}

/// Waits, on the database alone, until `table` holds `expected` rows.
async fn until_count(f: &Fixture, table: &str, expected: i64) {
    while f.count(table).await < expected {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn an_erasure_over_the_cap_is_refused_and_a_denied_one_takes_no_place() {
    let f = fixture_built(ats_core::extensions::Extensions::community(), |state| {
        state
            .with_erasure_limits(Limits {
                per_organization: 1,
                total: 3,
            })
            .with_lock_timeout(std::time::Duration::from_secs(60))
    })
    .await;
    assert_eq!(f.apply(&f.input().await).await.status, 202);
    let (_, admin) = f.user("admin@acme.example.com", OrgRole::Admin).await;
    let (_, member) = f.user("member@acme.example.com", OrgRole::Member).await;
    let (holder, pid) = lock(&f, HOLD_SUBMISSIONS).await;
    let waiting = f.spawn_erasure(&admin);
    testing::until_waiters_on(&f.app.pool, pid, 1).await;

    let refused = f.erase(&admin, erasure_of("kate@example.com")).await;
    assert_eq!(refused.status, 503, "{}", refused.text);
    let denied = f.erase(&member, erasure_of("kate@example.com")).await;
    assert_eq!(denied.status, 403, "{}", denied.text);

    holder.commit().await.unwrap();
    assert_eq!(waiting.await.unwrap().status, 200);
    let next = f.erase(&admin, erasure_of("kate@example.com")).await;
    assert_eq!(next.status, 200, "{}", next.text);
}

#[tokio::test]
async fn an_erasure_by_one_organization_reaches_nothing_of_another() {
    let f = fixture().await;
    assert_eq!(f.apply(&f.input().await).await.status, 202);
    let (other, _) = testing::create_organization(&f.app.pool, "globex").await;
    let admin = testing::insert_user(
        &f.app.pool,
        other,
        "admin@globex.example.com",
        OrgRole::Admin,
        None,
    )
    .await;
    let token = common::session_for(&f.app.pool, other, admin).await;

    let erased = f.erase(&token, erasure_of("kate@example.com")).await;

    assert_eq!(erased.json(), json!({ "deleted": 0 }), "{}", erased.text);
    assert_eq!(f.count("application_submissions").await, 1);
}

/// Shows names shortened and hides every other field, as the masker of an external reviewer does.
#[derive(Debug)]
struct MaskingAll;

impl PiiMasker for MaskingAll {
    fn mask(
        &self,
        _viewer: Viewer<'_>,
        _business_unit: BusinessUnitId,
        field: PiiField,
        value: &str,
    ) -> FieldView {
        match field {
            PiiField::FullName => FieldView::Visible(value.split(' ').take(1).collect()),
            _ => FieldView::Masked,
        }
    }
}

const PHONE: &str = "+14155550123";
const PROFILE: &str = "https://www.linkedin.com/in/kate-applicant";

struct Confirmed {
    /// Another candidate, who holds the submitted phone and profile URL.
    twin: String,
    candidate: String,
    application: String,
}

impl Fixture {
    async fn staff(&self, method: &str, path: &str, body: Option<Value>) -> TestResponse {
        call(&self.router, method, path, &self.owner, body).await
    }

    fn unit_path(&self, rest: &str) -> String {
        format!("/v1/business-units/{}/{rest}", self.unit)
    }

    /// An application with a phone and a profile URL another candidate holds, confirmed through
    /// its email link.
    async fn confirmed_application(&self) -> Confirmed {
        let twin = self
            .staff(
                "POST",
                &self.unit_path("candidates"),
                Some(
                    json!({ "full_name": "Other Person", "phone": PHONE, "linkedin_url": PROFILE }),
                ),
            )
            .await;
        assert_eq!(twin.status, 201, "{}", twin.text);
        let twin = twin.json()["id"].as_str().unwrap().to_owned();
        let mut input = self.input().await;
        input["phone"] = json!(PHONE);
        input["linkedin_url"] = json!(PROFILE);
        assert_eq!(self.apply(&input).await.status, 202);
        let opened = self
            .portal(
                "POST",
                "/v1/portal/application-confirmations",
                None,
                Some(json!({ "token": self.queued_token().await })),
            )
            .await;
        let cookie = opened.headers["set-cookie"].to_str().unwrap();
        let cookie = cookie.split(';').next().unwrap().to_owned();
        let submissions = "/v1/portal/application-submissions";
        let listed = self.portal("GET", submissions, Some(&cookie), None).await;
        let id = listed.json()["items"][0]["id"].as_str().unwrap().to_owned();
        let confirmed = self
            .portal(
                "POST",
                &format!("{submissions}/{id}/confirmation"),
                Some(&cookie),
                None,
            )
            .await;
        assert_eq!(confirmed.status, 200, "{}", confirmed.text);

        let candidates = self
            .staff("GET", &self.unit_path("candidates"), None)
            .await
            .json();
        let candidate = candidates["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["id"].as_str())
            .find(|id| *id != twin)
            .unwrap()
            .to_owned();
        let applications = self
            .staff(
                "GET",
                &self.unit_path(&format!("candidates/{candidate}/applications")),
                None,
            )
            .await
            .json();
        let application = applications["items"][0]["id"].as_str().unwrap().to_owned();
        Confirmed {
            twin,
            candidate,
            application,
        }
    }

    async fn audited(&self, action: &str) -> usize {
        testing::snapshot(&self.app.pool, "audit_logs")
            .await
            .iter()
            .filter(|row| row.contains(action))
            .count()
    }
}

#[tokio::test]
async fn staff_read_the_intake_and_the_documents_of_a_confirmed_application() {
    let f = fixture().await;
    let confirmed = f.confirmed_application().await;

    let application = f
        .staff(
            "GET",
            &f.unit_path(&format!("applications/{}", confirmed.application)),
            None,
        )
        .await;
    assert_eq!(application.status, 200, "{}", application.text);
    let intake = &application.json()["intake"];
    assert_eq!(intake["source"], "career_site");
    let submission = &intake["submissions"][0];
    assert_eq!(submission["confirmed_via"], "email_link");
    assert_eq!(submission["submitted_contact"]["phone"], PHONE);
    assert_eq!(
        submission["duplicate_hints"],
        json!([{ "candidate_id": confirmed.twin, "keys": ["phone", "linkedin_url"] }])
    );
    assert_eq!(submission["knockout"]["answers"][0]["disqualifying"], false);

    let documents = f.unit_path(&format!("candidates/{}/documents", confirmed.candidate));
    let listed = f.staff("GET", &documents, None).await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    let document = listed.json()["items"][0].clone();
    assert_eq!(document["file_name"], "cv.pdf");
    assert_eq!(document["id"], submission["document_id"]);
    assert_eq!(document["submission_id"], submission["id"]);
    let download = format!("{documents}/{}/download", document["id"].as_str().unwrap());
    let signed = f.staff("POST", &download, None).await;
    assert_eq!(signed.status, 200, "{}", signed.text);
    assert!(signed.json()["url"].is_string());
    assert_eq!(f.audited("candidate_document.downloaded").await, 1);

    let of_twin = f.unit_path(&format!(
        "candidates/{}/documents/{}/download",
        confirmed.twin,
        document["id"].as_str().unwrap()
    ));
    assert_eq!(f.staff("POST", &of_twin, None).await.status, 404);
}

#[tokio::test]
async fn a_masked_viewer_gets_no_key_hint_file_name_or_download() {
    let mut extensions = ats_core::extensions::Extensions::community();
    extensions.pii_masker = Arc::new(MaskingAll);
    let f = fixture_with(extensions).await;
    let confirmed = f.confirmed_application().await;

    let application = f
        .staff(
            "GET",
            &f.unit_path(&format!("applications/{}", confirmed.application)),
            None,
        )
        .await
        .json();
    let submission = &application["intake"]["submissions"][0];
    assert_eq!(submission["duplicate_hints"], json!([]));
    assert_eq!(submission["identity_mismatch"], json!([]));
    assert_eq!(
        submission["submitted_contact"],
        json!({
            "full_name": "Kate", "email": null, "phone": null,
            "linkedin_url": null, "country_code": null,
        })
    );

    let documents = f.unit_path(&format!("candidates/{}/documents", confirmed.candidate));
    let listed = f.staff("GET", &documents, None).await.json();
    let document = &listed["items"][0];
    assert_eq!(document["file_name"], Value::Null);
    let download = format!("{documents}/{}/download", document["id"].as_str().unwrap());
    assert_eq!(f.staff("POST", &download, None).await.status, 403);
    assert_eq!(f.audited("candidate_document.downloaded").await, 0);
}

#[tokio::test]
async fn staff_read_and_change_the_confirmation_email_ceiling_and_read_the_drops() {
    let f = fixture().await;
    assert_eq!(f.apply(&f.input().await).await.status, 202);
    let ceiling = "/v1/privacy/confirmation-emails";

    let usage = f.staff("GET", ceiling, None).await;
    assert_eq!(usage.status, 200, "{}", usage.text);
    assert_eq!(usage.json()["sent"], 1);
    assert_eq!(usage.json()["daily_ceiling"], 1000);
    assert_eq!(usage.json()["reached_at"], Value::Null);
    for refused in [99, 100_001] {
        let body = json!({ "daily_ceiling": refused });
        assert_eq!(f.staff("PUT", ceiling, Some(body)).await.status, 422);
    }
    let changed = f
        .staff("PUT", ceiling, Some(json!({ "daily_ceiling": 100 })))
        .await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    assert_eq!(changed.json()["daily_ceiling"], 100);
    assert_eq!(f.audited("confirmation_email.ceiling_changed").await, 1);
    let (_, member) = f.user("member@acme.example.com", OrgRole::Member).await;
    let body = json!({ "daily_ceiling": 200 });
    let refused = call(&f.router, "PUT", ceiling, &member, Some(body)).await;
    assert_eq!(refused.status, 403, "{}", refused.text);

    let drops = f.unit_path(&format!("jobs/{}/intake-drops", f.job));
    let none = f.staff("GET", &drops, None).await;
    assert_eq!(none.status, 200, "{}", none.text);
    assert_eq!(none.json()["items"], json!([]));
    // A sixth submission of one address from one place is over its limit.
    for _ in 0..5 {
        assert_eq!(f.apply(&f.input().await).await.status, 202);
    }
    let counted = f.staff("GET", &drops, None).await.json();
    assert_eq!(counted["items"][0]["reason"], "limit");
    assert_eq!(counted["items"][0]["dropped_count"], 1);
    let unknown = f.unit_path(&format!("jobs/{}/intake-drops", uuid::Uuid::new_v4()));
    assert_eq!(f.staff("GET", &unknown, None).await.status, 404);
}

/// Keeps every email it is given.
#[derive(Default)]
struct Outbox(std::sync::Mutex<Vec<OutboundEmail>>);

impl EmailSender for Outbox {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            let message_id = email.message_id().unwrap_or_default().to_owned();
            self.0.lock().unwrap().push(email);
            Ok(SentEmail { message_id })
        })
    }
}

/// The email without its two random values: the link token and the reference.
fn without_random(email: &OutboundEmail, reference: &str) -> String {
    let body = format!(
        "{}\n{}\n{}",
        email.subject(),
        email.text_body(),
        email.html_body().unwrap_or_default()
    )
    .replace(reference, "REFERENCE");
    let mut parts = body.split("#token=");
    let mut same = parts.next().unwrap().to_owned();
    for part in parts {
        let end = part
            .find(|c: char| !(c.is_ascii_alphanumeric() || "-_".contains(c)))
            .unwrap_or(part.len());
        same.push_str("#token=TOKEN");
        same.push_str(&part[end..]);
    }
    same
}

/// The `202` body without its random reference.
fn answer(response: &TestResponse) -> (Value, String) {
    assert_eq!(response.status, 202, "{}", response.text);
    let mut body = response.json();
    let reference = body["reference"].as_str().unwrap().to_owned();
    assert_eq!(reference.len(), 9);
    body["reference"] = json!("REFERENCE");
    (body, reference)
}

#[tokio::test]
async fn an_email_application_answers_alike_whatever_is_known_of_the_person() {
    let f = fixture().await;
    let pool = &f.app.pool;
    let other_unit = testing::create_business_unit(pool, f.organization, "Other").await;
    let unit = BusinessUnitId::from_uuid(f.unit.parse().unwrap());
    let actor = ats_core::ids::UserId::new();
    for (unit, email) in [
        (unit, "held@example.com"),
        (other_unit, "elsewhere@example.com"),
    ] {
        let now = ats_core::ai::Clock::now(f.app.clock.as_ref());
        testing::insert_candidate(pool, f.organization, unit, actor, "Held", email, now).await;
    }
    let twin = call(
        &f.router,
        "POST",
        &format!("/v1/business-units/{}/candidates", f.unit),
        &f.owner,
        Some(json!({ "full_name": "Twin", "phone": PHONE, "linkedin_url": PROFILE })),
    )
    .await;
    assert_eq!(twin.status, 201, "{}", twin.text);
    let outbox = Arc::new(Outbox::default());
    let mail = ConfirmationMail::new(
        pool.clone(),
        testing::digest_keys(),
        outbox.clone(),
        ORIGIN.to_owned(),
        f.app.clock.clone(),
        std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(600),
    );
    let mut input = f.input().await;
    let mut twin_keys = input.clone();
    twin_keys["phone"] = json!(PHONE);
    twin_keys["linkedin_url"] = json!(PROFILE);
    let mut honeypot = input.clone();
    honeypot["website"] = json!("https://spam.example");

    let mut cases = Vec::new();
    for (name, email, template, sends) in [
        ("nobody holds it", "nobody@example.com", &input, true),
        ("held in the unit", "held@example.com", &input, true),
        (
            "held in another unit",
            "elsewhere@example.com",
            &input,
            true,
        ),
        (
            "another's phone and URL",
            "keys@example.com",
            &twin_keys,
            true,
        ),
        ("repeat", "nobody@example.com", &input, true),
        ("third", "nobody@example.com", &input, true),
        (
            "over the email allowance",
            "nobody@example.com",
            &input,
            false,
        ),
        ("fifth", "nobody@example.com", &input, false),
        ("over the limit", "nobody@example.com", &input, false),
        ("honeypot", "bot@example.com", &honeypot, false),
    ] {
        let mut application = template.clone();
        application["email"] = json!(email);
        cases.push((name, application, sends));
    }

    let mut first: Option<(Value, String)> = None;
    for (name, application, sends) in cases {
        let sent = outbox.0.lock().unwrap().len();
        // One address sends every application under one email, so that its limit is reached.
        let peer = match application["email"].as_str() {
            Some("nobody@example.com") => PEER.to_owned(),
            _ => format!("203.0.113.{}", sent + 1),
        };
        let (body, reference) = answer(&f.apply_from(&application, PDF, &peer).await);
        mail.drain().await.unwrap();
        let emails = outbox.0.lock().unwrap();
        assert_eq!(emails.len(), sent + usize::from(sends), "{name}");
        let email = sends.then(|| without_random(emails.last().unwrap(), &reference));
        match &first {
            None => first = Some((body, email.expect("the first case sends"))),
            Some((expected_body, expected_email)) => {
                assert_eq!(&body, expected_body, "{name}");
                if let Some(email) = email {
                    assert_eq!(&email, expected_email, "{name}");
                }
            }
        }
    }
    // The dropped submission is audited, with its reason and nothing of the person.
    let audit = testing::snapshot(pool, "audit_logs").await;
    let dropped: Vec<&String> = audit
        .iter()
        .filter(|row| row.contains("application.submission_dropped"))
        .collect();
    assert_eq!(dropped.len(), 1);
    assert!(dropped[0].contains("limit"), "{}", dropped[0]);
    assert!(!dropped[0].contains("nobody@"), "{}", dropped[0]);

    input.as_object_mut().unwrap().remove("email");
    let mut shapes = Vec::new();
    let codes_before = f.channel.sent().len();
    for (phone, peer) in [(PHONE, "203.0.113.100"), ("+14155550188", "203.0.113.101")] {
        input["phone"] = json!(phone);
        let (mut body, _) = answer(&f.apply_from(&input, PDF, peer).await);
        for token in ["challenge_token", "confirmation_token"] {
            assert!(body[token].is_string(), "{phone}");
            body[token] = json!("TOKEN");
        }
        shapes.push(body);
    }
    f.app.background.idle().await;
    assert_eq!(shapes[0], shapes[1]);
    let codes = f.channel.sent().split_off(codes_before);
    assert_eq!(codes.len(), 2, "one code for each phone, held or not");
    assert!(
        codes
            .iter()
            .all(|sent| matches!(sent.message, CodeMessage::Code { .. }))
    );
}

#[tokio::test]
async fn a_kelvin_sign_address_attaches_to_the_holder_of_its_folded_form() {
    let f = fixture().await;
    let unit = BusinessUnitId::from_uuid(f.unit.parse().unwrap());
    testing::insert_candidate(
        &f.app.pool,
        f.organization,
        unit,
        ats_core::ids::UserId::new(),
        "Kate",
        "kate@example.com",
        ats_core::ai::Clock::now(f.app.clock.as_ref()),
    )
    .await;
    let mut input = f.input().await;
    input["email"] = json!("\u{212A}ate@example.com");
    assert_eq!(f.apply(&input).await.status, 202);

    let opened = f
        .portal(
            "POST",
            "/v1/portal/application-confirmations",
            None,
            Some(json!({ "token": f.queued_token().await })),
        )
        .await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.headers["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let submissions = "/v1/portal/application-submissions";
    let listed = f.portal("GET", submissions, Some(&cookie), None).await;
    let id = listed.json()["items"][0]["id"].as_str().unwrap().to_owned();
    let confirmation = format!("{submissions}/{id}/confirmation");
    let confirmed = f.portal("POST", &confirmation, Some(&cookie), None).await;

    assert_eq!(confirmed.status, 200, "{}", confirmed.text);
    assert_eq!(f.count("candidates").await, 1);
    assert_eq!(f.count("candidate_documents").await, 1);
}

/// The files the object store holds.
fn stored_files(directory: &std::path::Path) -> usize {
    std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| {
            if path.is_dir() {
                stored_files(&path)
            } else {
                1
            }
        })
        .sum()
}

#[tokio::test]
async fn a_full_shared_upload_limit_refuses_an_organization_under_its_own_cap() {
    let f = fixture_built(ats_core::extensions::Extensions::community(), |state| {
        state
            .with_upload_limits(Limits {
                per_organization: 2,
                total: 2,
            })
            .with_lock_timeout(std::time::Duration::from_secs(60))
    })
    .await;
    let globex = open_job(&f.app, "globex").await;
    let acme = f.input().await;
    let other = input_for(&f.router, "globex", &globex.job).await;
    let (holder, pid) = lock(&f, "SELECT id FROM jobs FOR UPDATE").await;
    let spawn = |request: Request<Body>| {
        let router = f.router.clone();
        tokio::spawn(async move { send(&router, request).await })
    };
    let first = spawn(f.request(&acme, PDF, PEER));
    testing::until_waiters_on(&f.app.pool, pid, 1).await;
    let second = spawn(request_for("globex", &globex.job, &other, PDF, PEER));
    testing::until_waiters_on(&f.app.pool, pid, 2).await;
    let orphans = f.count("upload_orphans").await;
    let files = stored_files(f._files.path());

    let refused = f.apply(&acme).await;

    assert_eq!(refused.status, 503, "{}", refused.text);
    assert_eq!(f.count("upload_orphans").await, orphans);
    assert_eq!(stored_files(f._files.path()), files);
    holder.commit().await.unwrap();
    assert_eq!(first.await.unwrap().status, 202);
    assert_eq!(second.await.unwrap().status, 202);
}

impl Fixture {
    fn spawn_apply(&self, input: &Value, peer: &str) -> tokio::task::JoinHandle<TestResponse> {
        let (router, request) = (self.router.clone(), self.request(input, PDF, peer));
        tokio::spawn(async move { send(&router, request).await })
    }
}

#[tokio::test]
async fn an_application_that_waits_for_an_erasure_is_kept() {
    let f = fixture().await;
    let input = f.input().await;
    assert_eq!(f.apply(&input).await.status, 202);
    let (_, admin) = f.user("admin@acme.example.com", OrgRole::Admin).await;
    let (holder, pid) = lock(&f, HOLD_SUBMISSIONS).await;
    let erasure = f.spawn_erasure(&admin);
    testing::until_waiters_on(&f.app.pool, pid, 1).await;
    let later = f.spawn_apply(&input, PEER);
    testing::until_waiters_on(&f.app.pool, pid, 2).await;
    holder.commit().await.unwrap();

    assert_eq!(erasure.await.unwrap().json(), json!({ "deleted": 1 }));
    assert_eq!(later.await.unwrap().status, 202);
    assert_eq!(f.count("application_submissions").await, 1);
}

#[tokio::test]
async fn an_erasure_that_waits_for_an_application_deletes_it() {
    let f = fixture().await;
    let input = f.input().await;
    let (_, admin) = f.user("admin@acme.example.com", OrgRole::Admin).await;
    let (holder, pid) = lock(&f, "SELECT id FROM jobs FOR UPDATE").await;
    let first = f.spawn_apply(&input, PEER);
    testing::until_waiters_on(&f.app.pool, pid, 1).await;
    let erasure = f.spawn_erasure(&admin);
    testing::until_waiters_on(&f.app.pool, pid, 2).await;
    holder.commit().await.unwrap();

    assert_eq!(first.await.unwrap().status, 202);
    assert_eq!(erasure.await.unwrap().json(), json!({ "deleted": 1 }));
    assert_eq!(f.count("application_submissions").await, 0);
}

#[tokio::test]
async fn an_erasure_whose_deletion_intent_fails_erases_nothing_and_can_be_retried() {
    let f = fixture().await;
    let input = f.input().await;
    assert_eq!(f.apply(&input).await.status, 202);
    assert_eq!(f.apply(&input).await.status, 202);
    let (_, admin) = f.user("admin@acme.example.com", OrgRole::Admin).await;
    // The second intent fails, after the first submission was already disposed of.
    for statement in [
        "CREATE FUNCTION refuse_second_intent() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF EXISTS (SELECT 1 FROM object_deletions) THEN RAISE EXCEPTION 'refused'; END IF;
             RETURN NEW;
         END $$",
        "CREATE TRIGGER refuse_second_intent BEFORE INSERT ON object_deletions
         FOR EACH ROW EXECUTE FUNCTION refuse_second_intent()",
    ] {
        sqlx::query(statement).execute(&f.app.pool).await.unwrap();
    }

    let failed = f.erase(&admin, erasure_of("kate@example.com")).await;

    assert!(failed.status.is_server_error(), "{}", failed.text);
    assert_eq!(f.count("application_submissions").await, 2);
    assert_eq!(f.count("confirmation_email_outbox").await, 2);
    assert_eq!(f.count("object_deletions").await, 0);
    assert_eq!(f.audited("application.submissions_erased").await, 0);
    sqlx::query("DROP TRIGGER refuse_second_intent ON object_deletions")
        .execute(&f.app.pool)
        .await
        .unwrap();
    let retried = f.erase(&admin, erasure_of("kate@example.com")).await;
    assert_eq!(retried.json(), json!({ "deleted": 2 }), "{}", retried.text);
}

/// Two units of one organization that hold one address (spec §11.4, ADR 0014 A11). `candidates`
/// and `submissions` are in the order the sweep claims them: the candidate IDs ascend and the
/// unconfirmed submission IDs descend. One unit's candidate also has a confirmed submission.
struct TwoUnits {
    f: Fixture,
    admin: String,
    candidates: [uuid::Uuid; 2],
    submissions: [uuid::Uuid; 2],
}

impl TwoUnits {
    async fn new() -> Self {
        let f = fixture().await;
        assert_eq!(f.apply(&f.input().await).await.status, 202);
        let opened = f
            .portal(
                "POST",
                "/v1/portal/application-confirmations",
                None,
                Some(json!({ "token": f.queued_token().await })),
            )
            .await;
        let cookie = opened.headers["set-cookie"].to_str().unwrap();
        let cookie = cookie.split(';').next().unwrap().to_owned();
        let list = "/v1/portal/application-submissions";
        let listed = f.portal("GET", list, Some(&cookie), None).await.json();
        let confirmed = listed["items"][0]["id"].as_str().unwrap();
        let path = format!("{list}/{confirmed}/confirmation");
        let response = f.portal("POST", &path, Some(&cookie), None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        let first = f.ids("SELECT id FROM candidates").await[0];

        let unit = testing::create_business_unit(&f.app.pool, f.organization, "second").await;
        // The job content is that of a US unit.
        f.ids(&format!(
            "UPDATE business_units SET country_code = 'US', currency_code = 'USD', \
             distance_unit = 'mi' WHERE id = '{unit}' RETURNING id"
        ))
        .await;
        let job = publish_job(&f.app, unit, &f.owner).await;
        let input = input_for(&f.router, "acme", &job).await;
        let request = request_for("acme", &job, &input, PDF, PEER);
        assert_eq!(send(&f.router, request).await.status, 202);
        assert_eq!(f.apply(&f.input().await).await.status, 202);
        let first_unit: uuid::Uuid = f.unit.parse().unwrap();
        let mut stored = Vec::new();
        for unit_id in [first_unit, unit.as_uuid()] {
            let ids = f
                .ids(&format!(
                    "SELECT id FROM application_submissions \
                     WHERE confirmed_at IS NULL AND business_unit_id = '{unit_id}'"
                ))
                .await;
            assert_eq!(ids.len(), 1, "one unconfirmed submission in {unit_id}");
            stored.push(ids[0]);
        }
        let [first_submission, second_submission] = stored[..] else {
            unreachable!("one per unit");
        };

        // Submission IDs are random, so the second candidate's ID is chosen against their order.
        let second = if second_submission < first_submission {
            uuid::Uuid::max()
        } else {
            uuid::Uuid::from_u128(1)
        };
        let kate = validate(
            CandidateDraft {
                full_name: "Kate Applicant".to_owned(),
                email: Some("kate@example.com".to_owned()),
                phone: None,
                phone_country_code: None,
                tax_id: None,
                linkedin_url: None,
                postal_code: None,
                country_code: None,
                locale: None,
            },
            &ValidationContext {
                organization: f.organization,
                unit_country: CountryCode::parse("US").unwrap(),
                keys: &testing::digest_keys(),
            },
        )
        .unwrap();
        let owner = f.ids("SELECT id FROM users").await[0];
        let mut tx = testing::tenant_tx(&f.app.pool, f.organization).await;
        ats_core::repo::candidates::create(
            &mut tx,
            &testing::digest_keys(),
            unit,
            CandidateId::from_uuid(second),
            &kate,
            CreatedBy::User(ats_core::ids::UserId::from_uuid(owner)),
            f.app.clock.now(),
            f.app.clock.now(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let mut claimed = [(first, first_submission), (second, second_submission)];
        claimed.sort_unstable();
        let candidates = claimed.map(|(candidate, _)| candidate);
        let submissions = claimed.map(|(_, submission)| submission);
        assert!(candidates[0] < candidates[1]);
        assert!(submissions[0] > submissions[1]);

        // The same address in another organization, which neither path may reach.
        let other = open_job(&f.app, "other").await;
        let input = input_for(&f.router, "other", &other.job).await;
        let request = request_for("other", &other.job, &input, PDF, PEER);
        assert_eq!(send(&f.router, request).await.status, 202);

        let (_, admin) = f.user("admin@acme.example.com", OrgRole::Admin).await;
        Self {
            f,
            admin,
            candidates,
            submissions,
        }
    }

    /// The production retention sweep, long after every candidate's retention ended.
    fn spawn_sweep(&self) -> tokio::task::JoinHandle<SweepReport> {
        let erasure = Erasure::new(self.f.app.pool.clone(), testing::digest_keys());
        let organization = self.f.organization;
        let later = self.f.app.clock.now() + jiff::SignedDuration::from_hours(3000 * 24);
        tokio::spawn(async move {
            sweep_organization(&erasure, organization, later)
                .await
                .unwrap()
        })
    }

    async fn anonymized(&self) -> Vec<uuid::Uuid> {
        self.f
            .ids("SELECT id FROM candidates WHERE anonymized_at IS NOT NULL ORDER BY id")
            .await
    }

    /// Which of the two unconfirmed submissions no transaction holds.
    async fn unlocked(&self) -> Vec<uuid::Uuid> {
        self.f
            .ids(&format!(
                "SELECT id FROM application_submissions WHERE confirmed_at IS NULL \
                 AND organization_id = '{}' ORDER BY id FOR UPDATE SKIP LOCKED",
                self.f.organization.as_uuid()
            ))
            .await
    }

    async fn assert_both_erased(&self, report: SweepReport) {
        assert_eq!(report.skipped_candidates, 0);
        assert_eq!(report.retention_anonymized, 2);
        assert_eq!(self.anonymized().await, self.candidates);
        assert_eq!(self.f.count("application_submissions").await, 0);
        let others = self.f.ids("SELECT id FROM application_submissions").await;
        assert_eq!(others.len(), 1, "the other organization keeps its own");
    }
}

impl Fixture {
    /// The IDs `sql` returns, over every organization.
    async fn ids(&self, sql: &str) -> Vec<uuid::Uuid> {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let ids = sqlx::query_scalar(sql).fetch_all(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        ids
    }
}

/// Both paths queue their first file deletion only after they locked a submission.
const HOLD_DELETIONS: &str = "LOCK TABLE object_deletions IN SHARE ROW EXCLUSIVE MODE";

#[tokio::test]
async fn the_sweep_commits_each_candidate_before_it_claims_the_next() {
    let t = TwoUnits::new().await;
    let [_, second] = t.submissions;
    let (holder, pid) = lock(
        &t.f,
        &format!("SELECT id FROM application_submissions WHERE id = '{second}' FOR UPDATE"),
    )
    .await;
    let mut sweep = t.spawn_sweep();
    testing::until_waiters_on_or_done(&t.f.app.pool, pid, 1, &mut sweep).await;

    assert_eq!(t.anonymized().await, t.candidates[..1]);

    holder.commit().await.unwrap();
    let report = sweep.await.unwrap();
    assert_eq!(report.retention_anonymized, 2);
}

#[tokio::test]
async fn a_staff_erasure_waits_for_the_sweeps_candidate_and_takes_the_other_unit() {
    let t = TwoUnits::new().await;
    let [_, second] = t.submissions;
    let (holder, pid) = lock(&t.f, HOLD_DELETIONS).await;
    let mut sweep = t.spawn_sweep();
    testing::until_waiters_on_or_done(&t.f.app.pool, pid, 1, &mut sweep).await;
    assert_eq!(t.unlocked().await, [second]);
    let erasure = t.f.spawn_erasure(&t.admin);
    testing::until_waiters_on(&t.f.app.pool, pid, 2).await;
    holder.commit().await.unwrap();

    let response = erasure.await.unwrap();
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json(), json!({ "deleted": 1 }));
    t.assert_both_erased(sweep.await.unwrap()).await;
}

#[tokio::test]
async fn the_sweep_waits_for_a_staff_erasure_that_holds_both_units() {
    let t = TwoUnits::new().await;
    let (holder, pid) = lock(&t.f, HOLD_DELETIONS).await;
    let erasure = t.f.spawn_erasure(&t.admin);
    testing::until_waiters_on(&t.f.app.pool, pid, 1).await;
    assert_eq!(t.unlocked().await, Vec::<uuid::Uuid>::new());
    let mut sweep = t.spawn_sweep();
    testing::until_waiters_on_or_done(&t.f.app.pool, pid, 2, &mut sweep).await;
    holder.commit().await.unwrap();

    let response = erasure.await.unwrap();
    assert_eq!(response.status, 200, "{}", response.text);
    // The confirmed submission is not the staff route's to delete.
    assert_eq!(response.json(), json!({ "deleted": 2 }));
    t.assert_both_erased(sweep.await.unwrap()).await;
}
