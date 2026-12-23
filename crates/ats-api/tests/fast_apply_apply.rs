//! ATS-005 S2: the public application and "Send a new code" operations
//! (career-site-and-fast-apply §7.6), over HTTP.

mod common;

use std::sync::Arc;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_core::auth::OrgRole;
use ats_core::email::{BoxFuture, EmailError, EmailSender, OutboundEmail, SentEmail};
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::fast_apply::delivery::ConfirmationMail;
use ats_core::fast_apply::upload::Limits;
use ats_core::identity::{CodeMessage, RecordingCodeChannel};
use ats_core::ids::BusinessUnitId;
use ats_core::storage::{ConfiguredStore, DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore};
use ats_core::testing;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};

use common::{AuthApp, ORIGIN, PEER, TestResponse, call, from_peer, send};

const BOUNDARY: &str = "veytor-test-boundary";
const PDF: &[u8] = b"%PDF-1.7\n% resume\n";

struct Fixture {
    app: AuthApp,
    router: Router,
    channel: Arc<RecordingCodeChannel>,
    organization: ats_core::ids::OrganizationId,
    job: String,
    unit: String,
    owner: String,
    _files: tempfile::TempDir,
}

async fn fixture() -> Fixture {
    fixture_with(ats_core::extensions::Extensions::community()).await
}

async fn fixture_with(extensions: ats_core::extensions::Extensions) -> Fixture {
    fixture_built(extensions, |state| state).await
}

async fn fixture_built(
    mut extensions: ats_core::extensions::Extensions,
    configure: impl FnOnce(AppState) -> AppState,
) -> Fixture {
    let app = AuthApp::new().await;
    let (organization, unit) = testing::create_organization(&app.pool, "acme").await;
    let owner_id = testing::insert_user(
        &app.pool,
        organization,
        "owner@acme.example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    let owner = common::session_for(&app.pool, organization, owner_id).await;
    let jobs = format!("/v1/business-units/{unit}/jobs");
    let content = json!({
        "title": "Platform Engineer",
        "description": "Build and run the services.",
        "contract_type": "full_time",
        "location_subdivision_code": "US-TX",
        "location_city": "Austin",
        "salary_min_cents": 9_000_000,
        "salary_max_cents": 12_000_000,
        "salary_period": "year",
        "knockout_questions": [
            { "question": "Are you authorized to work?", "disqualifying_answer": "no" }
        ],
        "scorecard_template": { "attributes": [
            { "name": "Systems thinking", "description": "Designs for failure." }
        ] },
        "requirements_json": { "criteria": [
            { "name": "Rust", "description": "Production services.", "weight": 100, "must_have": true }
        ] },
    });
    let ok = |response: TestResponse| {
        assert!(response.status.is_success(), "{}", response.text);
        response.json()
    };
    let job = ok(call(&app.router, "POST", &jobs, &owner, Some(content)).await);
    let id = job["id"].as_str().unwrap().to_owned();
    let pending = ok(call(
        &app.router,
        "POST",
        &format!("{jobs}/{id}/submit"),
        &owner,
        None,
    )
    .await);
    ok(call(
        &app.router,
        "POST",
        &format!("{jobs}/{id}/approve"),
        &owner,
        Some(json!({ "approval_id": pending["pending_approval"]["id"] })),
    )
    .await);

    let files = tempfile::tempdir().unwrap();
    let store = Arc::new(LocalFsObjectStore::new(
        files.path().to_path_buf(),
        b"0123456789abcdef0123456789abcdef".to_vec().into(),
        DEFAULT_MAX_OBJECT_BYTES,
        app.clock.clone(),
    ));
    let channel = Arc::new(RecordingCodeChannel::new());
    extensions.code_channel = channel.clone();
    let mut state = AppState::new(app.pool.clone(), testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            ..AuthConfig::default()
        })
        .with_extensions(extensions)
        .with_storage(ConfiguredStore::Local(store));
    state.background = app.background.clone();
    let state = configure(state);
    let router = ats_api::app::router(state, LayerConfig::default());
    Fixture {
        app,
        router,
        channel,
        organization,
        unit: unit.to_string(),
        owner,
        job: id,
        _files: files,
    }
}

impl Fixture {
    /// The `application` part a person who read the current form would send.
    async fn input(&self) -> Value {
        let form = common::get(
            &self.router,
            &format!(
                "/v1/public/organizations/acme/jobs/{}/application-form",
                self.job
            ),
        )
        .await
        .json();
        json!({
            "full_name": "Kate Applicant",
            "email": "kate@example.com",
            "locale": "en-US",
            "form_revision": form["form_revision"],
            "knockout_answers": [
                { "question_id": form["knockout_questions"][0]["id"], "answer": "yes" }
            ],
            "consents": [],
            "privacy_notice": {
                "version": form["privacy"]["privacy_notice"]["version"],
                "sha256": form["privacy"]["privacy_notice"]["sha256"],
            },
            "website": "",
        })
    }

    fn request(&self, input: &Value, file: &[u8], peer: &str) -> Request<Body> {
        let mut body = Vec::new();
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"application\"\r\n\r\n{input}\r\n--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"resume\"; filename=\"cv.pdf\"\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(file);
        body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
        let request = Request::post(format!(
            "/v1/public/organizations/acme/jobs/{}/applications",
            self.job
        ))
        .header("origin", ORIGIN)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap();
        from_peer(request, peer)
    }

    async fn apply_from(&self, input: &Value, file: &[u8], peer: &str) -> TestResponse {
        send(&self.router, self.request(input, file, peer)).await
    }

    async fn apply(&self, input: &Value) -> TestResponse {
        self.apply_from(input, PDF, PEER).await
    }

    async fn count(&self, table: &str) -> i64 {
        let mut tx = testing::tenant_tx(&self.app.pool, self.organization).await;
        let count = testing::count_rows(&mut tx, table).await;
        tx.commit().await.unwrap();
        count
    }
}

fn assert_field(response: &TestResponse, code: &str) {
    assert_eq!(response.status, 422, "{}", response.text);
    assert!(response.text.contains(code), "{}", response.text);
}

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
    assert_eq!(large.status, 413, "{}", large.text);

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
    /// The link token of the one queued confirmation email.
    async fn queued_token(&self) -> String {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let (link, nonce): (uuid::Uuid, Vec<u8>) =
            sqlx::query_as("SELECT portal_link_id, token_nonce FROM confirmation_email_outbox")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        tx.commit().await.unwrap();
        testing::digest_keys()
            .confirmation_token(self.organization, link, &nonce)
            .expose()
            .to_owned()
    }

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
            None,
            Some(json!({ "token": f.queued_token().await })),
        )
        .await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let set = opened.headers["set-cookie"].to_str().unwrap();
    assert!(set.starts_with("__Host-talvoro_confirmation="), "{set}");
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
    assert_eq!(signed_out.headers.get_all("set-cookie").iter().count(), 2);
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
    let f = fixture().await;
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
    assert_eq!(f.count("object_deletions").await, 0);

    let erased = f.erase(&admin, erasure_of(" Kate@Example.com ")).await;

    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_eq!(erased.json(), json!({ "deleted": 1 }));
    assert_eq!(f.count("application_submissions").await, 1);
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
