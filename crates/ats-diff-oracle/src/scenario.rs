//! The edition parity scenario (spec §9.3): every request is made by a user who is not an
//! external-client user, so the Community and Enterprise binaries must answer each one the same.
//!
//! It covers bootstrap, sign-in (failed and successful), `GET /v1/me`, the role matrix, business
//! unit creation and update (an external-client unit included), invitation, lookup, and
//! acceptance, a membership change, the member directory of an internal and an external-client
//! unit read by a non-reviewer, candidate creation, list, read, and update (an external-client
//! unit included, its candidates read by a non-reviewer), the `403` and `404` isolation cases,
//! the `Origin` check, and sign-out. Since ATS-002 S3 it ends with the privacy portal: a
//! candidate of an internal unit asks for a link, signs in with the emailed token, reads the
//! portal, grants and withdraws a consent, and signs out. Since ATS-008 S1a it also saves and
//! reads a job's screening questions and lists the messaging accounts. API keys join it with their
//! slice.

use std::fmt::Write as _;
use std::time::Duration;

use reqwest::Method;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, COOKIE, ORIGIN, SET_COOKIE};
use serde_json::{Value, json};

use crate::normalize::{Editions, Normalizer};
use ats_channel_inspector::{Inspector, OPENING, RESUME, WhatsappAccount};
use ats_core::messaging::tokens::PageTokenKey;

use crate::server::{self, Binary, EmailApi, Server};

const OWNER_PASSWORD: &str = "parity owner long password";
const OTHER_PASSWORD: &str = "parity other long password";
const RECRUITER_PASSWORD: &str = "parity recruiter long password";

/// Who sends a request.
#[derive(Debug, Clone, Copy)]
enum As<'a> {
    /// No session cookie.
    Anonymous,
    /// The session cookie of a signed-in user.
    User(&'a str),
    /// The portal session cookie of a signed-in candidate.
    Portal(&'a str),
    /// An API key in `Authorization: Bearer`.
    Key(&'a str),
}

/// What a request carries besides its method and path.
#[derive(Debug, Clone, Default)]
struct Request {
    body: Option<Value>,
    /// A multipart body with the deterministic boundary used by the interview fixture.
    interview_upload: Option<String>,
    /// The body as the transcript shows it, when it carries a secret the scenario read at run
    /// time (an invitation or portal link token).
    shown_body: Option<Value>,
    without_origin: bool,
    portal_session_reference: Option<String>,
    /// The token of a screening page link, never shown.
    screening_token: Option<String>,
    /// The token of an offer link, never shown.
    offer_token: Option<String>,
}

impl Request {
    fn json(body: Value) -> Self {
        Self {
            body: Some(body),
            ..Self::default()
        }
    }
}

/// One answer: status, `Set-Cookie`, and body.
#[derive(Debug)]
struct Answer {
    status: u16,
    session_cookie: Option<String>,
    /// The value of a `__Host-veytor_portal` cookie the answer set.
    portal_cookie: Option<String>,
    body: Value,
}

/// The ID of the scenario's first organization, which a license names.
pub const ORGANIZATION_ID: &str = "0199c0de-0000-7000-8000-000000000001";

/// Runs the scenario and writes the transcript.
struct Run {
    client: reqwest::Client,
    server: Option<Server>,
    normalizer: Normalizer,
    out: String,
    step: usize,
}

impl Run {
    fn heading(&mut self, title: &str) {
        self.step += 1;
        let _ = write!(self.out, "\n## {}. {title}\n\n", self.step);
    }

    fn json_lines(&mut self, prefix: &str, body: &Value) {
        let normalized = self.normalizer.body(body);
        let pretty = serde_json::to_string_pretty(&normalized).expect("JSON");
        for line in pretty.lines() {
            let _ = writeln!(self.out, "{prefix}{line}");
        }
    }

    async fn call(
        &mut self,
        title: &str,
        who: As<'_>,
        method: Method,
        path: &str,
        request: Request,
    ) -> Answer {
        self.heading(title);
        let shown_path = self.normalizer.text(path);
        let _ = writeln!(self.out, "> {method} {shown_path}");
        match who {
            As::User(_) => {
                let _ = writeln!(self.out, "> cookie: session");
            }
            As::Portal(_) => {
                let _ = writeln!(self.out, "> cookie: portal");
            }
            As::Key(_) => {
                let _ = writeln!(self.out, "> authorization: Bearer <api-key>");
            }
            As::Anonymous => {}
        }
        if request.offer_token.is_some() {
            let _ = writeln!(self.out, "> authorization: Offer <offer-token>");
        }
        if request.screening_token.is_some() {
            let _ = writeln!(self.out, "> authorization: Screening <screening-token>");
        }
        if request.without_origin {
            let _ = writeln!(self.out, "> (no Origin)");
        }
        if let Some(reference) = &request.portal_session_reference {
            let shown = self.normalizer.text(reference);
            let _ = writeln!(self.out, "> veytor-portal-session-reference: {shown}");
        }
        if let Some(body) = request.shown_body.as_ref().or(request.body.as_ref()) {
            self.json_lines("> ", body);
        }

        let server = self.server.as_ref().expect("the server is running");
        let mut builder = self
            .client
            .request(method, format!("{}{path}", server.base_url));
        if !request.without_origin {
            builder = builder.header(ORIGIN, server::ORIGIN);
        }
        match who {
            As::User(cookie) => {
                builder = builder.header(COOKIE, format!("__Host-veytor_session={cookie}"));
            }
            As::Portal(cookie) => {
                builder = builder.header(COOKIE, format!("__Host-veytor_portal={cookie}"));
            }
            As::Key(key) => {
                builder = builder.header(AUTHORIZATION, format!("Bearer {key}"));
            }
            As::Anonymous => {}
        }
        if let Some(token) = &request.offer_token {
            builder = builder.header(AUTHORIZATION, format!("Offer {token}"));
        }
        if let Some(token) = &request.screening_token {
            builder = builder.header(AUTHORIZATION, format!("Screening {token}"));
        }
        if let Some(reference) = &request.portal_session_reference {
            builder = builder.header("veytor-portal-session-reference", reference);
        }
        if let Some(body) = &request.body {
            builder = builder
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        if let Some(body) = request.interview_upload {
            builder = builder
                .header(CONTENT_TYPE, "multipart/form-data; boundary=parity")
                .body(body);
        }
        let response = builder.send().await.unwrap_or_else(|err| {
            panic!(
                "step {} ({title}): {err:?}\nserver log:\n{}",
                self.step,
                server.recent_log()
            )
        });
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_owned();
        let set_cookie: Vec<String> = response
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok().map(str::to_owned))
            .collect();
        let bytes = response.bytes().await.expect("the body");
        let body: Value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };

        let _ = writeln!(self.out, "< {status} {content_type}");
        for header in &set_cookie {
            let shown = self.normalizer.set_cookie(header);
            let _ = writeln!(self.out, "< set-cookie: {shown}");
        }
        let session_cookie = cookie_value(&set_cookie, "__Host-veytor_session");
        let portal_cookie = cookie_value(&set_cookie, "__Host-veytor_portal");
        if !body.is_null() {
            self.json_lines("< ", &body);
        }
        Answer {
            status,
            session_cookie,
            portal_cookie,
            body,
        }
    }

    /// Waits for the worker to settle the notice before a recorded read depends on its state.
    async fn wait_for_notice(&self, cookie: &str, unit: &str, candidate: &str) {
        let server = self.server.as_ref().expect("the server is running");
        let url = format!(
            "{}/v1/business-units/{unit}/candidates/{candidate}",
            server.base_url
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let response = self
                    .client
                    .get(&url)
                    .header(COOKIE, format!("__Host-veytor_session={cookie}"))
                    .send()
                    .await
                    .expect("read the candidate's notice")
                    .error_for_status()
                    .expect("the candidate is visible")
                    .bytes()
                    .await
                    .expect("a candidate response");
                let candidate: Value = serde_json::from_slice(&response).expect("a JSON candidate");
                match candidate["privacy_notice"]["status"].as_str() {
                    Some("sent") => break,
                    Some("pending") => {}
                    status => panic!("unexpected privacy notice status: {status:?}"),
                }
            }
        })
        .await
        .expect("the notice was accepted and settled");
    }

    async fn sign_in(&mut self, title: &str, slug: &str, email: &str, password: &str) -> String {
        let answer = self
            .call(
                title,
                As::Anonymous,
                Method::POST,
                "/v1/auth/sessions",
                Request::json(json!({
                    "organization_slug": slug, "email": email, "password": password,
                })),
            )
            .await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.session_cookie.expect("a session cookie")
    }

    /// `hidden` arguments fix what a run needs without appearing in the transcript.
    fn bootstrap(&mut self, binary: &Binary, args: &[&str], hidden: &[&str], password: &str) {
        self.heading("bootstrap");
        let _ = writeln!(self.out, "$ <binary> bootstrap {}", args.join(" "));
        let output = binary.bootstrap(&[args, hidden].concat(), password);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            output.status.success(),
            "bootstrap failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let _ = writeln!(self.out, "exit {}", output.status.code().unwrap_or(-1));
        for line in stdout.lines() {
            let shown = self.normalizer.text(line);
            let _ = writeln!(self.out, "| {shown}");
        }
    }
}

/// The value of the first non-empty `name` cookie among `set_cookie` headers.
///
/// A response may set several cookies; a later header for another cookie
/// never clears a value found earlier.
fn cookie_value(set_cookie: &[String], name: &str) -> Option<String> {
    set_cookie.iter().find_map(|header| {
        header
            .strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('='))
            .and_then(|rest| rest.split(';').next())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

fn id(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_else(|| panic!("an ID: {value}"))
        .to_owned()
}

/// The token in the link of the last message sent (`…#token=<token>`).
fn last_link_token(email: &EmailApi) -> String {
    let sent = email.sent();
    link_token(sent.last().expect("an email was sent"))
}

fn link_token(message: &Value) -> String {
    let text = message["text"].as_str().expect("a text body");
    let start = text.find("#token=").expect("a link with a token") + "#token=".len();
    text[start..]
        .split(|c: char| c.is_whitespace())
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// Waits for the offer email to `to` and returns the token of its link.
async fn offer_link_token(email: &EmailApi, to: &str) -> String {
    let recipient = json!([to]);
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(message) = email.sent().iter().find(|message| {
                message["to"] == recipient
                    && message["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("/offer/open#token="))
            }) {
                return link_token(message);
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the offer email")
}

/// Waits for the recipient and message kind, even if another candidate's email was sent after it.
async fn candidate_email(email: &EmailApi, to: &str, kind: &str) -> Value {
    let recipient = json!([to]);
    let tag = json!({"name": "kind", "value": kind});
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(message) = email.sent().into_iter().find(|message| {
                message["to"] == recipient
                    && message["tags"]
                        .as_array()
                        .is_some_and(|tags| tags.contains(&tag))
            }) {
                return message;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the recipient's email")
}

/// Resume matching and talent pool search, as the owner. The run has no LLM provider and no
/// object storage, so nobody has a parsed resume or a score: what is compared is that each
/// edition serves the operation. Nothing recorded depends on whether a job has run.
async fn matching_and_talent_search(
    run: &mut Run,
    owner: As<'_>,
    unit: &str,
    job: &str,
    application: &str,
    candidate: &str,
) {
    let settings_path = format!("{job}/match-settings");
    let parses = format!("/v1/business-units/{unit}/candidates/{candidate}/resume-parses");
    let fit = format!("/v1/business-units/{unit}/applications/{application}/fit");
    let pool = format!("/v1/business-units/{unit}/talent-pool");

    let listed = run
        .call(
            "the owner lists the candidate's resume parses",
            owner,
            Method::GET,
            &parses,
            Request::default(),
        )
        .await;
    assert_eq!(listed.status, 200, "{}", listed.body);
    let parse = run
        .call(
            "a parse of a document the candidate does not have is refused",
            owner,
            Method::POST,
            &parses,
            Request::json(json!({ "document_id": "0199c0de-0000-7000-8000-0000000000d0" })),
        )
        .await;
    assert_eq!(parse.status, 422, "{}", parse.body);

    let read = run
        .call(
            "the owner reads the job's match settings",
            owner,
            Method::GET,
            &settings_path,
            Request::default(),
        )
        .await;
    assert_eq!(read.status, 200, "{}", read.body);
    let save = |overall_skill: u8, recent_skill: u8| {
        Request::json(json!({
            "weights": {
                "overall_skill": overall_skill, "recent_skill": recent_skill, "seniority": 10,
            },
            "recency_window_months": 24,
            "seniority_level": "senior",
            "expected_version": read.body["version"],
        }))
    };
    let saved = run
        .call(
            "the owner changes the match weights",
            owner,
            Method::PUT,
            &settings_path,
            save(60, 30),
        )
        .await;
    assert_eq!(saved.status, 200, "{}", saved.body);
    let outdated = run
        .call(
            "a save from the outdated version is refused",
            owner,
            Method::PUT,
            &settings_path,
            save(20, 70),
        )
        .await;
    assert_eq!(outdated.status, 409, "{}", outdated.body);
    assert_eq!(
        outdated.body["type"],
        "urn:talvoro:problem:match-settings-changed"
    );
    let reread = run
        .call(
            "the match settings still hold the first save",
            owner,
            Method::GET,
            &settings_path,
            Request::default(),
        )
        .await;
    assert_eq!(reread.status, 200, "{}", reread.body);
    assert_eq!(reread.body, saved.body);

    let ranking = run
        .call(
            "the owner reads the job's ranking",
            owner,
            Method::GET,
            &format!("{job}/ranking"),
            Request::default(),
        )
        .await;
    assert_eq!(ranking.status, 200, "{}", ranking.body);
    let detail = run
        .call(
            "the owner reads the application's fit",
            owner,
            Method::GET,
            &fit,
            Request::default(),
        )
        .await;
    assert_eq!(detail.status, 200, "{}", detail.body);
    let evaluation = run
        .call(
            "an evaluation without the candidate's consent is refused",
            owner,
            Method::POST,
            &format!("{fit}/evaluate"),
            Request::default(),
        )
        .await;
    assert_eq!(evaluation.status, 409, "{}", evaluation.body);
    assert_eq!(
        evaluation.body["type"],
        "urn:talvoro:problem:consent-required"
    );

    // Nobody agreed to the talent pool, so the search and the lookup find nobody, indexed or not.
    let searched = run
        .call(
            "the owner searches the talent pool",
            owner,
            Method::POST,
            &format!("{pool}/search"),
            Request::json(json!({ "semantic_text": "platform engineer", "filter": {} })),
        )
        .await;
    assert_eq!(searched.status, 200, "{}", searched.body);
    let looked_up = run
        .call(
            "the owner looks a candidate up by email address",
            owner,
            Method::POST,
            &format!("{pool}/lookup"),
            Request::json(json!({ "key": "carla@candidates.example" })),
        )
        .await;
    assert_eq!(looked_up.status, 200, "{}", looked_up.body);
    assert_eq!(looked_up.body["items"], json!([]));
    let plain_words = run
        .call(
            "a search in plain words needs an AI provider",
            owner,
            Method::POST,
            &format!("{pool}/natural-search"),
            Request::json(json!({ "query": "platform engineers who know Rust" })),
        )
        .await;
    assert_eq!(plain_words.status, 409, "{}", plain_words.body);
    assert_eq!(
        plain_words.body["type"],
        "urn:talvoro:problem:ai-not-configured"
    );
}

/// A scheduling link (ATS-012 S3), for a candidate without an email, so no invitation is sent
/// while the run reads. No operation connects a calendar yet, so the owner's connection is
/// written to the database.
async fn scheduling_link(
    run: &mut Run,
    owner: As<'_>,
    database_url: &str,
    owner_id: &str,
    engineering: &str,
    job: &str,
) {
    let preferences = run
        .call(
            "the owner saves their scheduling preferences",
            owner,
            Method::PUT,
            "/v1/me/scheduling-preferences",
            Request::json(json!({
                "time_zone": "Etc/UTC",
                "weekly_hours": { "mon": [{ "start": "09:00", "end": "17:00" }] },
            })),
        )
        .await;
    assert_eq!(preferences.status, 200, "{}", preferences.body);
    connect_calendar(database_url, owner_id).await;
    let candidate = run
        .call(
            "the owner adds a candidate without an email",
            owner,
            Method::POST,
            &format!("/v1/business-units/{engineering}/candidates"),
            Request::json(json!({
                "full_name": "Rui Costa",
                "linkedin_url": "https://www.linkedin.com/in/rui-costa",
            })),
        )
        .await;
    assert_eq!(candidate.status, 201, "{}", candidate.body);
    let application = run
        .call(
            "the owner adds that candidate to the job",
            owner,
            Method::POST,
            &format!("{job}/applications"),
            Request::json(json!({ "candidate_id": candidate.body["id"] })),
        )
        .await;
    assert_eq!(application.status, 201, "{}", application.body);
    let template = run
        .call(
            "the owner creates an assessment template",
            owner,
            Method::POST,
            &format!("/v1/business-units/{engineering}/assessment-templates"),
            Request::json(json!({"kind": "disc", "title": "Work preferences"})),
        )
        .await;
    assert_eq!(template.status, 201, "{}", template.body);
    let sent = run
        .call(
            "the owner sends an assessment to the candidate without an email",
            owner,
            Method::POST,
            &format!(
                "/v1/business-units/{engineering}/applications/{}/assessments",
                id(&application.body["id"])
            ),
            Request::json(json!({"template_id": template.body["id"]})),
        )
        .await;
    assert_eq!(sent.status, 201, "{}", sent.body);
    assert_eq!(sent.body["invitation_email"], "no_email");
    let link = run
        .call(
            "the owner creates a scheduling link",
            owner,
            Method::POST,
            &format!(
                "/v1/business-units/{engineering}/applications/{}/scheduling-links",
                id(&application.body["id"])
            ),
            Request::json(json!({
                "interviewer_user_id": owner_id,
                "title": "Technical interview",
                "duration_minutes": 45,
            })),
        )
        .await;
    assert_eq!(link.status, 201, "{}", link.body);
}

async fn connect_calendar(database_url: &str, user_id: &str) {
    use sqlx::Connection as _;
    let mut connection = sqlx::PgConnection::connect(database_url)
        .await
        .expect("connect to the scenario database");
    let mut tx = connection.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    sqlx::query(
        "INSERT INTO calendar_connections (id, organization_id, user_id, provider,
             provider_account_id, refresh_token, granted_scopes, status, revision, token_version,
             created_at, updated_at)
         VALUES (gen_random_uuid(), $1::uuid, $2::uuid, 'google', 'parity', '\\x00', '{}',
             'active', 1, 1, now(), now())",
    )
    .bind(ORGANIZATION_ID)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .expect("connect the calendar");
    tx.commit().await.expect("commit the connection");
}

/// A screening session started on WhatsApp (ATS-008 S2): a Brazilian job, the messaging
/// account, and a candidate with a phone. It comes last, because the opening is delivered in the
/// background: nothing recorded depends on when.
async fn started_screening(run: &mut Run, owner: As<'_>, engineering: &str) {
    let jobs = format!("/v1/business-units/{engineering}/jobs");
    let created = run
        .call(
            "create a job draft in Brazil",
            owner,
            Method::POST,
            &jobs,
            Request::json(json!({
                "title": "Support Analyst",
                "description": "Answer customers.",
                "contract_type": "clt",
                "location_country_code": "BR",
                "location_subdivision_code": "BR-SP",
                "requirements_json": { "criteria": [
                    { "name": "Portuguese", "description": "Native.", "weight": 100, "must_have": true },
                ] },
            })),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.body);
    let job = format!("{jobs}/{}", id(&created.body["id"]));
    let submitted = run
        .call(
            "submit the Brazilian job for approval",
            owner,
            Method::POST,
            &format!("{job}/submit"),
            Request::default(),
        )
        .await;
    assert_eq!(submitted.status, 200, "{}", submitted.body);
    let approved = run
        .call(
            "the owner approves the Brazilian job",
            owner,
            Method::POST,
            &format!("{job}/approve"),
            Request::json(json!({ "approval_id": submitted.body["pending_approval"]["id"] })),
        )
        .await;
    assert_eq!(approved.status, 200, "{}", approved.body);
    let saved = run
        .call(
            "the owner saves screening questions on the Brazilian job",
            owner,
            Method::PUT,
            &format!("{job}/screening-questions"),
            Request::json(json!({ "questions": [{
                "text": "Which shifts can you work?",
                "criteria": [{ "text": "Names at least one shift" }],
            }] })),
        )
        .await;
    assert_eq!(saved.status, 200, "{}", saved.body);
    let languages = json!({ "en-US": "en_US", "pt-BR": "pt_BR" });
    let account = run
        .call(
            "the owner adds the WhatsApp account",
            owner,
            Method::POST,
            "/v1/messaging/accounts",
            Request::json(json!({
                "kind": "whatsapp",
                "display_name": "Recruiting",
                "sender_id": "100",
                "provider_account_id": "200",
                "access_secret": "parity-access-token",
                "webhook_secret": "parity-app-secret",
                "templates": {
                    "opening": { "name": OPENING, "languages": languages },
                    "resume": { "name": RESUME, "languages": languages },
                },
            })),
        )
        .await;
    assert_eq!(account.status, 201, "{}", account.body);
    let candidate = run
        .call(
            "the owner creates a candidate with a Brazilian phone",
            owner,
            Method::POST,
            &format!("/v1/business-units/{engineering}/candidates"),
            Request::json(json!({
                "full_name": "Bruna Screening",
                "phone": "+5511987650000",
                "locale": "pt-BR",
            })),
        )
        .await;
    assert_eq!(candidate.status, 201, "{}", candidate.body);
    let application = run
        .call(
            "the owner adds the candidate to the Brazilian job",
            owner,
            Method::POST,
            &format!("{job}/applications"),
            Request::json(json!({ "candidate_id": candidate.body["id"] })),
        )
        .await;
    assert_eq!(application.status, 201, "{}", application.body);
    let started = run
        .call(
            "the owner starts a screening on WhatsApp",
            owner,
            Method::POST,
            &format!(
                "/v1/business-units/{engineering}/applications/{}/screening-sessions",
                id(&application.body["id"])
            ),
            Request::json(json!({ "contact_attestation": true })),
        )
        .await;
    assert_eq!(started.status, 201, "{}", started.body);
    // The candidate's page, with the token the opening's link carries. It reads the same
    // whether the opening has been delivered or not.
    let page_key =
        PageTokenKey::from_lookup(&|_| Some(server::SCREENING_PAGE_TOKEN_KEY.to_owned()))
            .expect("a valid page key")
            .expect("a page key");
    let session = id(&started.body["id"]).parse().expect("a session ID");
    let page = run
        .call(
            "the candidate reads the screening page with the link",
            As::Anonymous,
            Method::GET,
            "/v1/screening/current",
            Request {
                screening_token: Some(page_key.page_token(session).expose().to_owned()),
                ..Request::default()
            },
        )
        .await;
    assert_eq!(page.status, 200, "{}", page.body);
}

/// Runs the scenario against `binary` on a fresh database and returns the normalized
/// transcript.
pub async fn run(binary: &Binary, editions: Editions) -> String {
    let email = EmailApi::start().await;
    let mut run = Run {
        client: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            // A fresh connection per request: no request depends on how the server keeps
            // idle connections.
            .pool_max_idle_per_host(0)
            .build()
            .expect("an HTTP client"),
        server: None,
        normalizer: Normalizer::with_editions(editions),
        out: String::from(
            "# Edition parity transcript (spec §9.3)\n\
             #\n\
             # The same scenario, run against the Community binary and the Enterprise binary,\n\
             # must reproduce this file. IDs, timestamps, cookies, API keys, and the `edition`\n\
             # of `Me` are normalized. Regenerate it with UPDATE_TRANSCRIPT=1; never edit it.\n",
        ),
        step: 0,
    };
    let inspector = Inspector::start(vec![WhatsappAccount::new(
        "100",
        "200",
        "parity-access-token",
        "parity-app-secret",
    )])
    .await
    .expect("the WhatsApp stand-in");
    // `serve` migrates the database before it serves; bootstrap needs the schema.
    run.server = Some(binary.serve(&email.base_url, &inspector.graph_url()));

    run.bootstrap(
        binary,
        &[
            "--org-slug",
            "acme",
            "--org-name",
            "Acme Recruiting",
            "--country",
            "DE",
            "--owner-email",
            "owner@acme.example",
            "--owner-name",
            "Olivia Owner",
        ],
        &["--org-id", ORGANIZATION_ID],
        OWNER_PASSWORD,
    );
    run.bootstrap(
        binary,
        &[
            "--org-slug",
            "globex",
            "--org-name",
            "Globex Staffing",
            "--country",
            "BR",
            "--owner-email",
            "owner@globex.example",
            "--owner-name",
            "Gabriel Globex",
        ],
        &[],
        OTHER_PASSWORD,
    );

    let anonymous = run
        .call(
            "GET /v1/me without a session",
            As::Anonymous,
            Method::GET,
            "/v1/me",
            Request::default(),
        )
        .await;
    assert_eq!(anonymous.status, 401);
    run.call(
        "sign-in with a wrong password",
        As::Anonymous,
        Method::POST,
        "/v1/auth/sessions",
        Request::json(json!({
            "organization_slug": "acme", "email": "owner@acme.example", "password": "wrong password value",
        })),
    )
    .await;
    run.call(
        "sign-in without Origin",
        As::Anonymous,
        Method::POST,
        "/v1/auth/sessions",
        Request {
            without_origin: true,
            ..Request::json(json!({
                "organization_slug": "acme", "email": "owner@acme.example", "password": OWNER_PASSWORD,
            }))
        },
    )
    .await;
    let owner = run
        .sign_in(
            "sign-in as the owner",
            "acme",
            "owner@acme.example",
            OWNER_PASSWORD,
        )
        .await;
    let owner = As::User(&owner);
    let owner_me = run
        .call(
            "GET /v1/me",
            owner,
            Method::GET,
            "/v1/me",
            Request::default(),
        )
        .await;
    let owner_id = id(&owner_me.body["user"]["id"]);
    run.call(
        "the role matrix",
        owner,
        Method::GET,
        "/v1/roles",
        Request::default(),
    )
    .await;
    run.call(
        "the license status",
        owner,
        Method::GET,
        "/v1/license",
        Request::default(),
    )
    .await;
    let units = run
        .call(
            "the owner's business units",
            owner,
            Method::GET,
            "/v1/business-units",
            Request::default(),
        )
        .await;
    let first_unit = id(&units.body["business_units"][0]["id"]);

    let agency = run
        .call(
            "create an external-client business unit",
            owner,
            Method::POST,
            "/v1/business-units",
            Request::json(json!({
                "name": "Acme Client Agency", "country_code": "BR", "is_external_client": true,
            })),
        )
        .await;
    assert_eq!(agency.status, 201, "{}", agency.body);
    let agency = id(&agency.body["id"]);
    run.call(
        "update the external-client business unit",
        owner,
        Method::PATCH,
        &format!("/v1/business-units/{agency}"),
        Request::json(json!({ "name": "Acme Client Agency Brazil", "tax_id": null })),
    )
    .await;
    let engineering = run
        .call(
            "create an internal business unit",
            owner,
            Method::POST,
            "/v1/business-units",
            Request::json(json!({ "name": "Acme Engineering", "country_code": "US" })),
        )
        .await;
    assert_eq!(engineering.status, 201, "{}", engineering.body);
    let engineering = id(&engineering.body["id"]);

    let invited = run
        .call(
            "invite a recruiter",
            owner,
            Method::POST,
            "/v1/invitations",
            Request::json(json!({
                "email": "rita@acme.example",
                "org_role": "member",
                "memberships": [{ "business_unit_id": engineering, "role": "recruiter" }],
            })),
        )
        .await;
    assert_eq!(invited.status, 201, "{}", invited.body);
    {
        let sent = email.sent();
        let message = sent.last().expect("the invitation email");
        let _ = writeln!(
            run.out,
            "email to {}: {}",
            message["to"], message["subject"]
        );
    }
    let token = last_link_token(&email);
    run.call(
        "pending invitations",
        owner,
        Method::GET,
        "/v1/invitations",
        Request::default(),
    )
    .await;
    run.call(
        "look up the invitation",
        As::Anonymous,
        Method::POST,
        "/v1/invitations/lookup",
        Request {
            body: Some(json!({ "token": token })),
            shown_body: Some(json!({ "token": "<invitation-token>" })),
            without_origin: false,
            ..Request::default()
        },
    )
    .await;
    let accepted = run
        .call(
            "accept the invitation",
            As::Anonymous,
            Method::POST,
            "/v1/invitations/accept",
            Request {
                body: Some(json!({
                    "token": token, "display_name": "Rita Recruiter", "password": RECRUITER_PASSWORD,
                })),
                shown_body: Some(json!({
                    "token": "<invitation-token>", "display_name": "Rita Recruiter", "password": RECRUITER_PASSWORD,
                })),
                without_origin: false,
                ..Request::default()
            },
        )
        .await;
    assert_eq!(accepted.status, 200, "{}", accepted.body);
    let recruiter_id = id(&accepted.body["user"]["id"]);
    let recruiter_cookie = accepted.session_cookie.expect("a session cookie");
    let recruiter = As::User(&recruiter_cookie);

    run.call(
        "the recruiter reads their unit's member directory",
        recruiter,
        Method::GET,
        &format!("/v1/business-units/{engineering}/members"),
        Request::default(),
    )
    .await;
    let candidate = run
        .call(
            "the recruiter creates a candidate",
            recruiter,
            Method::POST,
            &format!("/v1/business-units/{engineering}/candidates"),
            Request::json(json!({
                "full_name": "Carla Candidate",
                "email": "Carla@Candidates.example",
                "phone": "+14155550123",
                "country_code": "DE",
            })),
        )
        .await;
    assert_eq!(candidate.status, 201, "{}", candidate.body);
    let candidate = id(&candidate.body["id"]);
    run.wait_for_notice(&recruiter_cookie, &engineering, &candidate)
        .await;
    run.call(
        "409: the same email again in the unit",
        recruiter,
        Method::POST,
        &format!("/v1/business-units/{engineering}/candidates"),
        Request::json(json!({ "full_name": "Carla Again", "email": "carla@candidates.example" })),
    )
    .await;
    // ATS-002 I1: an email is optional; each of the four keys alone identifies a candidate.
    let phone_only = run
        .call(
            "the recruiter creates a candidate with only a phone (no email)",
            recruiter,
            Method::POST,
            &format!("/v1/business-units/{engineering}/candidates"),
            Request::json(json!({ "full_name": "Paulo Phone", "phone": "+1 (415) 555-0188" })),
        )
        .await;
    assert_eq!(phone_only.status, 201, "{}", phone_only.body);
    run.call(
        "409: the same phone again, in another spelling, lists the holder",
        recruiter,
        Method::POST,
        &format!("/v1/business-units/{engineering}/candidates"),
        Request::json(json!({ "full_name": "Paulo Again", "phone": "(415) 555-0188", "phone_country_code": "US" })),
    )
    .await;
    run.call(
        "422: a candidate with no key",
        recruiter,
        Method::POST,
        &format!("/v1/business-units/{engineering}/candidates"),
        Request::json(json!({ "full_name": "Nobody" })),
    )
    .await;
    run.call(
        "422: clearing the last key of a candidate",
        recruiter,
        Method::PATCH,
        &format!(
            "/v1/business-units/{engineering}/candidates/{}",
            id(&phone_only.body["id"])
        ),
        Request::json(json!({ "phone": null })),
    )
    .await;
    run.call(
        "422: a candidate with invalid fields",
        recruiter,
        Method::POST,
        &format!("/v1/business-units/{engineering}/candidates"),
        Request::json(json!({ "full_name": " ", "email": "nope", "phone": "12ab34" })),
    )
    .await;
    run.call(
        "the recruiter lists the unit's candidates",
        recruiter,
        Method::GET,
        &format!("/v1/business-units/{engineering}/candidates"),
        Request::default(),
    )
    .await;
    run.call(
        "the recruiter reads the candidate",
        recruiter,
        Method::GET,
        &format!("/v1/business-units/{engineering}/candidates/{candidate}"),
        Request::default(),
    )
    .await;
    run.call(
        "the recruiter updates the candidate",
        recruiter,
        Method::PATCH,
        &format!("/v1/business-units/{engineering}/candidates/{candidate}"),
        Request::json(json!({ "country_code": null, "locale": "pt-BR", "phone": null })),
    )
    .await;
    let agency_candidate = run
        .call(
            "the same person as a candidate of the external-client unit",
            owner,
            Method::POST,
            &format!("/v1/business-units/{agency}/candidates"),
            Request::json(json!({
                "full_name": "Carla Candidate",
                "email": "carla@candidates.example",
                "phone": "+5511987654321",
            })),
        )
        .await;
    assert_eq!(agency_candidate.status, 201, "{}", agency_candidate.body);
    let As::User(owner_cookie) = owner else {
        unreachable!("the owner has a session")
    };
    run.wait_for_notice(owner_cookie, &agency, &id(&agency_candidate.body["id"]))
        .await;
    run.call(
        "the owner lists the external-client unit's candidates",
        owner,
        Method::GET,
        &format!("/v1/business-units/{agency}/candidates?limit=10"),
        Request::default(),
    )
    .await;
    run.call(
        "404: a candidate of another unit",
        recruiter,
        Method::GET,
        &format!(
            "/v1/business-units/{engineering}/candidates/{}",
            id(&agency_candidate.body["id"])
        ),
        Request::default(),
    )
    .await;

    run.call(
        "move the recruiter to the external-client unit as an interviewer",
        owner,
        Method::PUT,
        &format!("/v1/users/{recruiter_id}/memberships"),
        // One membership: a user's memberships are listed by unit ID, which differs per run.
        Request::json(json!([{ "business_unit_id": agency, "role": "interviewer" }])),
    )
    .await;
    run.call(
        "an interviewer reads the external-client unit's member directory",
        recruiter,
        Method::GET,
        &format!("/v1/business-units/{agency}/members"),
        Request::default(),
    )
    .await;
    run.call(
        "the owner reads the external-client unit's member directory",
        owner,
        Method::GET,
        &format!("/v1/business-units/{agency}/members"),
        Request::default(),
    )
    .await;
    run.call(
        "the member's view of themselves",
        recruiter,
        Method::GET,
        "/v1/me",
        Request::default(),
    )
    .await;
    run.call(
        "the users of the organization",
        owner,
        Method::GET,
        "/v1/users",
        Request::default(),
    )
    .await;

    run.call(
        "the owner reads the default outreach cap",
        owner,
        Method::GET,
        "/v1/organization",
        Request::default(),
    )
    .await;
    run.call(
        "the owner changes only the outreach cap",
        owner,
        Method::PATCH,
        "/v1/organization",
        Request::json(json!({ "outreach_daily_cap": 200 })),
    )
    .await;
    run.call(
        "the member reads the organization without the outreach cap",
        recruiter,
        Method::GET,
        "/v1/organization",
        Request::default(),
    )
    .await;

    // 403: the caller's own organization, without the permission.
    run.call(
        "403: a member reads a unit they no longer have a role in",
        recruiter,
        Method::GET,
        &format!("/v1/business-units/{engineering}/members"),
        Request::default(),
    )
    .await;
    run.call(
        "403: a member reads a unit they never had a role in",
        recruiter,
        Method::GET,
        &format!("/v1/business-units/{first_unit}/members"),
        Request::default(),
    )
    .await;
    run.call(
        "403: an interviewer lists the external-client unit's candidates",
        recruiter,
        Method::GET,
        &format!("/v1/business-units/{agency}/candidates"),
        Request::default(),
    )
    .await;
    run.call(
        "403: a member updates a candidate of a unit they no longer have a role in",
        recruiter,
        Method::PATCH,
        &format!("/v1/business-units/{engineering}/candidates/{candidate}"),
        Request::json(json!({ "full_name": "Taken Over" })),
    )
    .await;
    run.call(
        "403: a member changes the organization",
        recruiter,
        Method::PATCH,
        "/v1/organization",
        Request::json(json!({ "name": "Taken Over" })),
    )
    .await;
    run.call(
        "403: a member invites someone",
        recruiter,
        Method::POST,
        "/v1/invitations",
        Request::json(
            json!({ "email": "x@acme.example", "org_role": "member", "memberships": [] }),
        ),
    )
    .await;

    // 404: another organization's resources.
    let other = run
        .sign_in(
            "sign-in as the other organization's owner",
            "globex",
            "owner@globex.example",
            OTHER_PASSWORD,
        )
        .await;
    let other = As::User(&other);
    let other_units = run
        .call(
            "the other organization's business units",
            other,
            Method::GET,
            "/v1/business-units",
            Request::default(),
        )
        .await;
    let other_unit = id(&other_units.body["business_units"][0]["id"]);
    run.call(
        "404: a unit of another organization",
        owner,
        Method::GET,
        &format!("/v1/business-units/{other_unit}"),
        Request::default(),
    )
    .await;
    run.call(
        "404: the member directory of another organization's unit",
        owner,
        Method::GET,
        &format!("/v1/business-units/{other_unit}/members"),
        Request::default(),
    )
    .await;
    run.call(
        "404: the candidates of another organization's unit",
        owner,
        Method::GET,
        &format!("/v1/business-units/{other_unit}/candidates"),
        Request::default(),
    )
    .await;
    run.call(
        "404: a candidate of another organization",
        other,
        Method::GET,
        &format!("/v1/business-units/{other_unit}/candidates/{candidate}"),
        Request::default(),
    )
    .await;
    run.call(
        "404: a user of another organization",
        other,
        Method::PATCH,
        &format!("/v1/users/{recruiter_id}"),
        Request::json(json!({ "display_name": "Renamed" })),
    )
    .await;

    run.call(
        "sign out",
        recruiter,
        Method::DELETE,
        "/v1/auth/sessions/current",
        Request::default(),
    )
    .await;
    run.call(
        "the ended session is refused",
        recruiter,
        Method::GET,
        "/v1/me",
        Request::default(),
    )
    .await;

    // Asynchronous screening (ATS-008 S1a): the owner drafts a job, saves its screening
    // questions, reads them back, has one refused by the legal guardrail, and lists the
    // organization's messaging accounts (none yet).
    let screening_job = run
        .call(
            "the owner creates a job for screening",
            owner,
            Method::POST,
            &format!("/v1/business-units/{engineering}/jobs"),
            Request::json(json!({ "title": "Line cook" })),
        )
        .await;
    assert_eq!(screening_job.status, 201, "{}", screening_job.body);
    let screening_job = screening_job.body["id"]
        .as_str()
        .expect("the job's ID")
        .to_owned();
    let screening_path =
        format!("/v1/business-units/{engineering}/jobs/{screening_job}/screening-questions");
    run.call(
        "the owner saves the job's screening questions",
        owner,
        Method::PUT,
        &screening_path,
        Request::json(json!({ "questions": [{
            "text": "Tell us about a kitchen you ran.",
            "criteria": [{ "text": "Names the size of the team" }],
        }] })),
    )
    .await;
    run.call(
        "the owner reads the job's screening questions",
        owner,
        Method::GET,
        &screening_path,
        Request::default(),
    )
    .await;
    run.call(
        "a screening question about pregnancy is refused",
        owner,
        Method::PUT,
        &screening_path,
        Request::json(json!({ "questions": [{
            "text": "Are you pregnant?",
            "criteria": [{ "text": "Answers honestly" }],
        }] })),
    )
    .await;
    run.call(
        "the owner lists the messaging accounts",
        owner,
        Method::GET,
        "/v1/messaging/accounts",
        Request::default(),
    )
    .await;

    // The privacy portal (ATS-002 S3): a candidate of an internal unit signs in with the link
    // emailed to them, reads the portal, grants and withdraws a consent, and signs out.
    let portal_candidate = run
        .call(
            "the owner creates a candidate for the privacy portal",
            owner,
            Method::POST,
            &format!("/v1/business-units/{engineering}/candidates"),
            Request::json(json!({
                "full_name": "Paula Portal",
                "email": "paula@candidates.example",
                "locale": "en-US",
            })),
        )
        .await;
    assert_eq!(portal_candidate.status, 201, "{}", portal_candidate.body);
    let notice = candidate_email(&email, "paula@candidates.example", "privacy_notice").await;
    let notice_token = link_token(&notice);
    run.call(
        "the candidate asks for a privacy portal link",
        As::Anonymous,
        Method::POST,
        "/v1/portal/links",
        Request::json(json!({
            "organization_slug": "acme", "email": "paula@candidates.example",
        })),
    )
    .await;
    let message = candidate_email(&email, "paula@candidates.example", "portal_link").await;
    let _ = writeln!(
        run.out,
        "email to {}: {}",
        message["to"], message["subject"]
    );
    let token = link_token(&message);
    let opened = run
        .call(
            "the candidate signs in to the privacy portal",
            As::Anonymous,
            Method::POST,
            "/v1/portal/sessions",
            Request {
                body: Some(json!({ "token": token })),
                shown_body: Some(json!({ "token": "<portal-token>" })),
                without_origin: false,
                ..Request::default()
            },
        )
        .await;
    assert_eq!(opened.status, 200, "{}", opened.body);
    let portal_cookie = opened.portal_cookie.expect("a portal cookie");
    let portal = As::Portal(&portal_cookie);
    let me = run
        .call(
            "the candidate reads the privacy portal",
            portal,
            Method::GET,
            "/v1/portal/me",
            Request::default(),
        )
        .await;
    assert_eq!(me.status, 200, "{}", me.body);
    let reference = me.body["session_reference"]
        .as_str()
        .expect("a portal session reference");
    assert_eq!(opened.body["session_reference"], reference);
    let review = run
        .call(
            "the candidate requests a human review",
            portal,
            Method::POST,
            "/v1/portal/requests",
            Request::json(json!({ "kind": "human_review", "message": "Please review my record.", "session_reference": reference })),
        )
        .await;
    assert_eq!(review.status, 201, "{}", review.body);
    let request_id = review.body["id"].as_str().expect("a review request ID");
    let resolved = run
        .call(
            "the owner resolves the review",
            owner,
            Method::POST,
            &format!("/v1/business-units/{engineering}/privacy-requests/{request_id}/resolve"),
            Request::json(json!({
                "resolution": "confirmed", "response": "We reviewed your record.",
            })),
        )
        .await;
    assert_eq!(resolved.status, 200, "{}", resolved.body);
    let detail = run
        .call(
            "the candidate reads the review response",
            portal,
            Method::GET,
            &format!("/v1/portal/requests/{request_id}"),
            Request::default(),
        )
        .await;
    assert_eq!(detail.status, 200, "{}", detail.body);
    let register = run
        .call(
            "the owner reads the completed review in the register",
            owner,
            Method::GET,
            "/v1/privacy-requests?kind=human_review&status=completed",
            Request::default(),
        )
        .await;
    assert_eq!(register.status, 200, "{}", register.body);
    let missing = run
        .call(
            "an export without the displayed session reference is refused",
            portal,
            Method::GET,
            "/v1/portal/export",
            Request::default(),
        )
        .await;
    assert_eq!(missing.status, 422, "{}", missing.body);
    let changed = run
        .call(
            "an export from a different portal session is refused",
            portal,
            Method::GET,
            "/v1/portal/export",
            Request {
                portal_session_reference: Some("previous-session-reference".to_owned()),
                ..Request::default()
            },
        )
        .await;
    assert_eq!(changed.status, 409, "{}", changed.body);
    assert_eq!(
        changed.body["type"],
        "urn:talvoro:problem:portal-session-changed"
    );
    let export = run
        .call(
            "the candidate downloads their export",
            portal,
            Method::GET,
            "/v1/portal/export",
            Request {
                portal_session_reference: Some(reference.to_owned()),
                ..Request::default()
            },
        )
        .await;
    assert_eq!(export.status, 200, "{}", export.body);
    assert_eq!(export.body["assessments"], json!([]));
    let candidate_id = portal_candidate.body["id"]
        .as_str()
        .expect("a candidate ID");
    let export = run
        .call(
            "the owner generates an export for the candidate",
            owner,
            Method::POST,
            &format!("/v1/business-units/{engineering}/candidates/{candidate_id}/export"),
            Request::default(),
        )
        .await;
    assert_eq!(export.status, 200, "{}", export.body);

    assert_eq!(export.body["assessments"], json!([]));
    let notice = me.body["notices"]["ai_scoring"].clone();
    for (title, action) in [
        ("the candidate grants consent to AI scoring", "grant"),
        ("the candidate withdraws consent to AI scoring", "withdraw"),
    ] {
        let decided = run
            .call(
                title,
                portal,
                Method::PUT,
                "/v1/portal/consents/ai_scoring",
                Request::json(json!({
                    "action": action,
                    "notice_version": notice["version"],
                    "notice_sha256": notice["sha256"],
                    "session_reference": reference,
                })),
            )
            .await;
        assert_eq!(decided.status, 200, "{}", decided.body);
    }
    let corrected = run
        .call(
            "the owner corrects the candidate's email address",
            owner,
            Method::PATCH,
            &format!("/v1/business-units/{engineering}/candidates/{candidate_id}"),
            Request::json(json!({ "email": "paula.corrected@candidates.example" })),
        )
        .await;
    assert_eq!(corrected.status, 200, "{}", corrected.body);
    let refused = run
        .call(
            "the ended portal session is refused",
            portal,
            Method::GET,
            "/v1/portal/me",
            Request::default(),
        )
        .await;
    assert_eq!(refused.status, 401, "{}", refused.body);
    let refused = run
        .call(
            "the ended portal link is refused",
            As::Anonymous,
            Method::POST,
            "/v1/portal/sessions",
            Request {
                body: Some(json!({ "token": notice_token })),
                shown_body: Some(json!({ "token": "<portal-token>" })),
                without_origin: false,
                ..Request::default()
            },
        )
        .await;
    assert_eq!(refused.status, 400, "{}", refused.body);
    run.call(
        "the candidate signs out of the privacy portal",
        portal,
        Method::DELETE,
        "/v1/portal/sessions/current",
        Request::default(),
    )
    .await;
    let erasure = format!("/v1/business-units/{engineering}/candidates/{candidate_id}/erasure");
    for title in [
        "the owner erases the candidate",
        "erasing the candidate again returns the same receipt",
    ] {
        let erased = run
            .call(
                title,
                owner,
                Method::POST,
                &erasure,
                Request::json(json!({ "confirm": true })),
            )
            .await;
        assert_eq!(erased.status, 200, "{}", erased.body);
    }

    let issued_key = run
        .call(
            "create an API key",
            owner,
            Method::POST,
            "/v1/api-keys",
            Request::json(json!({
                "name": "Edition parity",
                "grant": { "role": "recruiter", "business_unit_id": first_unit },
            })),
        )
        .await;
    assert_eq!(issued_key.status, 201);

    // Bearer authentication (ATS-001 S8a2): the organization-wide key reads `GET /v1/me`
    // and creates a business unit without an `Origin`.
    let admin_key = run
        .call(
            "create an organization-wide API key",
            owner,
            Method::POST,
            "/v1/api-keys",
            Request::json(json!({
                "name": "Parity admin key",
                "grant": { "role": "admin" },
            })),
        )
        .await;
    assert_eq!(admin_key.status, 201, "{}", admin_key.body);
    let admin_key = admin_key.body["key"]
        .as_str()
        .expect("the full key")
        .to_owned();
    let admin = As::Key(&admin_key);
    let me = run
        .call(
            "GET /v1/me with the organization-wide API key",
            admin,
            Method::GET,
            "/v1/me",
            Request::default(),
        )
        .await;
    assert_eq!(me.status, 200, "{}", me.body);
    let made_unit = run
        .call(
            "the organization-wide key creates a business unit without Origin",
            admin,
            Method::POST,
            "/v1/business-units",
            Request {
                without_origin: true,
                ..Request::json(json!({
                    "name": "Acme Integrations",
                    "country_code": "DE",
                }))
            },
        )
        .await;
    assert_eq!(made_unit.status, 201, "{}", made_unit.body);

    let edition = run
        .call(
            "GET /v1/edition without a session",
            As::Anonymous,
            Method::GET,
            "/v1/edition",
            Request::default(),
        )
        .await;
    assert_eq!(edition.status, 200, "{}", edition.body);
    // The public edition is install-wide: another organization's license changes it alone.
    if editions == Editions::Normalize
        || editions
            == (Editions::Keep {
                public_as_community: false,
            })
    {
        assert_eq!(edition.body["edition"], me.body["edition"]);
    }
    let jobs = format!("/v1/business-units/{engineering}/jobs");
    let created = run
        .call(
            "create a job draft",
            owner,
            Method::POST,
            &jobs,
            Request::json(json!({
                "title": "Platform Engineer",
                "description": "Build and run the services.",
                "contract_type": "full_time",
                "location_subdivision_code": "US-TX",
                "requirements_json": { "criteria": [
                    { "name": "Rust", "description": "Production services.", "weight": 100, "must_have": true },
                ] },
            })),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.body);
    let job = format!("{jobs}/{}", id(&created.body["id"]));
    let read = run
        .call(
            "read the job draft",
            owner,
            Method::GET,
            &job,
            Request::default(),
        )
        .await;
    assert_eq!(read.status, 200, "{}", read.body);
    assert_eq!(read.body["status"], "draft");

    let submitted = run
        .call(
            "submit the job for approval",
            owner,
            Method::POST,
            &format!("{job}/submit"),
            Request::default(),
        )
        .await;
    assert_eq!(submitted.status, 200, "{}", submitted.body);
    assert_eq!(submitted.body["status"], "pending_approval");

    let approved = run
        .call(
            "the owner approves the job",
            owner,
            Method::POST,
            &format!("{job}/approve"),
            Request::json(json!({ "approval_id": submitted.body["pending_approval"]["id"] })),
        )
        .await;
    assert_eq!(approved.status, 200, "{}", approved.body);
    assert_eq!(approved.body["status"], "open");

    // Referral links (ATS-005 S3): one per job and referrer, and the caller's own list.
    for (title, status) in [
        ("the owner creates a referral link to the open job", 201),
        ("the same request answers with the same link", 200),
    ] {
        let link = run
            .call(
                title,
                owner,
                Method::POST,
                &format!("{job}/referral-links"),
                Request::default(),
            )
            .await;
        assert_eq!(link.status, status, "{}", link.body);
    }
    let links = run
        .call(
            "the owner lists their referral links",
            owner,
            Method::GET,
            &format!("/v1/business-units/{engineering}/referral-links"),
            Request::default(),
        )
        .await;
    assert_eq!(links.status, 200, "{}", links.body);

    // Interviewer pools (ATS-012 S1).
    let pool = run
        .call(
            "the owner creates an interviewer pool",
            owner,
            Method::POST,
            &format!("/v1/business-units/{engineering}/interviewer-pools"),
            Request::json(json!({
                "name": "Engineering panel",
                "allocation": "round_robin",
                "member_user_ids": [owner_id],
            })),
        )
        .await;
    assert_eq!(pool.status, 201, "{}", pool.body);

    let stages = run
        .call(
            "list the job's default pipeline stages",
            owner,
            Method::GET,
            &format!("{job}/stages"),
            Request::default(),
        )
        .await;
    assert_eq!(stages.status, 200, "{}", stages.body);
    let applied = id(&stages.body["items"][0]["id"]);
    let screening = id(&stages.body["items"][1]["id"]);
    let configured = run
        .call(
            "configure the screening stage email",
            owner,
            Method::PATCH,
            &format!("{job}/stages/{screening}"),
            Request::json(json!({
                "entry_automations": [{ "type": "send_candidate_email",
                    "subject": "Hello {{candidate_name}}", "body": "Thank you for applying." }]
            })),
        )
        .await;
    assert_eq!(configured.status, 200, "{}", configured.body);
    let application = run
        .call(
            "the owner adds a candidate to the open job",
            owner,
            Method::POST,
            &format!("{job}/applications"),
            Request::json(json!({ "candidate_id": candidate })),
        )
        .await;
    assert_eq!(application.status, 201, "{}", application.body);
    // Screening sessions (ATS-008 S1b): neither edition's binary has a channel adapter yet, so
    // both list the same unavailable channels, refuse the start, and hold no session.
    let screening_application = format!(
        "/v1/business-units/{engineering}/applications/{}",
        id(&application.body["id"])
    );
    // The fixture grants recording consent for the application candidate. This candidate
    // has no portal session, and the scenario's separate portal candidate is erased.
    {
        use sqlx::Connection as _;
        let mut connection = sqlx::PgConnection::connect(&binary.database_url)
            .await
            .unwrap();
        let mut tx = connection.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(ORGANIZATION_ID)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO privacy_consents
            (id, organization_id, business_unit_id, candidate_id, purpose, action,
             notice_pack_id, notice_version, notice_sha256, locale, source, evidence_message_id, occurred_at)
            VALUES (gen_random_uuid(), $1::uuid, $2::uuid, $3::uuid, 'interview_recording', 'granted',
                    'us', 1, repeat('a', 64), 'en-US', 'portal', 'fixture@example.test', '2026-01-01T00:00:00Z')")
            .bind(ORGANIZATION_ID).bind(&engineering).bind(&candidate)
            .execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    let invitation = run
        .call(
            "invite a candidate to an AI interview",
            owner,
            Method::POST,
            &format!("{screening_application}/recorded-interviews/ai"),
            Request::json(json!({"stage_id":screening})),
        )
        .await;
    assert_eq!(invitation.status, 403);
    assert_eq!(
        invitation.body["type"],
        "urn:talvoro:problem:enterprise-feature"
    );
    let upload = format!(
        "--parity\r\nContent-Disposition: form-data; name=\"stage_id\"\r\n\r\n{screening}\r\n\
         --parity\r\nContent-Disposition: form-data; name=\"interviewer_user_id\"\r\n\r\n{owner_id}\r\n\
         --parity\r\nContent-Disposition: form-data; name=\"transcript\"; filename=\"meeting.vtt\"\r\n\
         Content-Type: text/vtt\r\n\r\nWEBVTT\n\n00:00.000 --> 00:01.000\nAlex: Built a pipeline\r\n--parity--\r\n"
    );
    let interview = run
        .call(
            "upload a recorded interview",
            owner,
            Method::POST,
            &format!("{screening_application}/recorded-interviews/copilot"),
            Request {
                interview_upload: Some(upload),
                ..Request::default()
            },
        )
        .await;
    assert_eq!(interview.status, 201, "{}", interview.body);
    let path = format!(
        "/v1/business-units/{engineering}/recorded-interviews/{}",
        id(&interview.body["id"])
    );
    let roles = run
        .call(
            "assign the candidate speaker",
            owner,
            Method::PUT,
            &format!("{path}/speakers"),
            Request::json(json!({"roles":[{"label":"Alex","role":"candidate"}]})),
        )
        .await;
    assert_eq!(roles.status, 200, "{}", roles.body);
    let transcript = run
        .call(
            "search the interview transcript",
            owner,
            Method::GET,
            &format!("{path}/transcript?q=PIPELINE"),
            Request::default(),
        )
        .await;
    assert_eq!(transcript.status, 200, "{}", transcript.body);
    assert_eq!(transcript.body["matches"], json!([1]));
    let saved = run
        .call(
            "the owner saves screening questions on the open job",
            owner,
            Method::PUT,
            &format!("{job}/screening-questions"),
            Request::json(json!({ "questions": [{
                "text": "Which shifts can you work?",
                "criteria": [{ "text": "Names at least one shift" }],
            }] })),
        )
        .await;
    assert_eq!(saved.status, 200, "{}", saved.body);
    let channels = run
        .call(
            "the owner lists the screening channels of the application",
            owner,
            Method::GET,
            &format!("{screening_application}/screening/channels"),
            Request::default(),
        )
        .await;
    assert_eq!(channels.status, 200, "{}", channels.body);
    let refused = run
        .call(
            "a screening start without an available channel is refused",
            owner,
            Method::POST,
            &format!("{screening_application}/screening-sessions"),
            Request::json(json!({})),
        )
        .await;
    assert_eq!(refused.status, 409, "{}", refused.body);
    let sessions = run
        .call(
            "the owner lists the application's screening sessions",
            owner,
            Method::GET,
            &format!("{screening_application}/screening-sessions"),
            Request::default(),
        )
        .await;
    assert_eq!(sessions.status, 200, "{}", sessions.body);
    let moved = run
        .call(
            "the organization-wide key moves the application",
            admin,
            Method::POST,
            &format!(
                "/v1/business-units/{engineering}/applications/{}/move-stage",
                id(&application.body["id"])
            ),
            Request::json(json!({ "from_stage_id": applied, "to_stage_id": screening, "expected_revision": 0 })),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", moved.body);
    assert_eq!(moved.body["stage_id"], screening);
    assert_eq!(moved.body["automation_runs"][0]["status"], "pending");
    let message = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(message) = email.sent().into_iter().find(|message| {
                message["to"] == json!(["carla@candidates.example"])
                    && message["subject"] == "Hello Carla Candidate"
            }) {
                return message;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the stage entry email");
    assert_eq!(message["text"], "Thank you for applying.");
    let _ = writeln!(
        run.out,
        "email to {}: {}",
        message["to"], message["subject"]
    );

    // Offers (ATS-015 S1): created, submitted, and approved in both editions.
    let created_offer = run
        .call(
            "the owner drafts an offer",
            owner,
            Method::POST,
            &format!(
                "/v1/business-units/{engineering}/applications/{}/offers",
                id(&application.body["id"])
            ),
            Request::json(json!({
                "job_opening_id": approved.body["openings"][0]["id"],
                "start_date": "2099-01-05",
                "base_salary_cents": 12_000_000,
                "approver_user_ids": [approved.body["created_by"]["id"]],
            })),
        )
        .await;
    assert_eq!(created_offer.status, 201, "{}", created_offer.body);
    let offer = format!(
        "/v1/business-units/{engineering}/offers/{}",
        id(&created_offer.body["id"])
    );
    let pending_offer = run
        .call(
            "the owner submits the offer",
            owner,
            Method::POST,
            &format!("{offer}/submit"),
            Request::default(),
        )
        .await;
    assert_eq!(pending_offer.status, 200, "{}", pending_offer.body);
    let approved_offer = run
        .call(
            "the owner approves their own offer",
            owner,
            Method::POST,
            &format!("{offer}/approve"),
            Request::json(json!({
                "revision": pending_offer.body["revision"],
                "recipient_tag": pending_offer.body["recipient"]["tag"],
            })),
        )
        .await;
    assert_eq!(approved_offer.status, 200, "{}", approved_offer.body);
    assert_eq!(approved_offer.body["status"], "approved");

    // Offer dispatch (ATS-015 S2): sent by email, then read with the link, in both editions.
    let sent_offer = run
        .call(
            "the owner sends the offer",
            owner,
            Method::POST,
            &format!("{offer}/send"),
            Request::json(json!({})),
        )
        .await;
    assert_eq!(sent_offer.status, 200, "{}", sent_offer.body);
    let offer_token = offer_link_token(&email, "carla@candidates.example").await;
    let read_offer = run
        .call(
            "the candidate reads the offer with the link",
            As::Anonymous,
            Method::GET,
            "/v1/offers/current",
            Request {
                offer_token: Some(offer_token.clone()),
                ..Request::default()
            },
        )
        .await;
    assert_eq!(read_offer.status, 200, "{}", read_offer.body);

    // Blind scorecards (ATS-004 S3): the same lock and instant unlock hold in both editions.
    let membership = run
        .call(
            "give the former recruiter interview access in engineering",
            owner,
            Method::PUT,
            &format!("/v1/users/{recruiter_id}/memberships"),
            Request::json(json!([{"business_unit_id": engineering, "role": "interviewer"}])),
        )
        .await;
    assert_eq!(membership.status, 200);
    let interviewer_cookie = run
        .sign_in(
            "sign-in as the interviewer",
            "acme",
            "rita@acme.example",
            RECRUITER_PASSWORD,
        )
        .await;
    let interviewer = As::User(&interviewer_cookie);
    let template = run
        .call(
            "the owner sets a scorecard template",
            owner,
            Method::PUT,
            &format!("{job}/stages/{screening}/scorecard-template"),
            Request::json(json!({"attributes":[{"name":"Communication"}]})),
        )
        .await;
    assert_eq!(template.status, 200);
    let attribute = id(&template.body["attributes"][0]["id"]);
    let application_path = format!(
        "/v1/business-units/{engineering}/applications/{}",
        id(&application.body["id"])
    );
    let stage_path = format!("{application_path}/stages/{screening}");
    let panel = run
        .call(
            "the owner sets the panel",
            owner,
            Method::PUT,
            &format!("{stage_path}/panel"),
            Request::json(json!({"user_ids":[owner_id, recruiter_id]})),
        )
        .await;
    assert_eq!(panel.status, 200);
    let synthesis = format!("{path}/synthesis");
    let pending = run
        .call(
            "request a cited draft",
            owner,
            Method::POST,
            &synthesis,
            Request::default(),
        )
        .await;
    assert_eq!(pending.status, 202, "{}", pending.body);
    assert_eq!(pending.body["status"], "pending");
    let draft = run
        .call(
            "read the current draft",
            owner,
            Method::GET,
            &synthesis,
            Request::default(),
        )
        .await;
    assert_eq!(draft.status, 200, "{}", draft.body);
    assert_eq!(draft.body["id"], pending.body["id"]);
    let denied = run
        .call(
            "deny a peer without interview read access",
            interviewer,
            Method::GET,
            &synthesis,
            Request::default(),
        )
        .await;
    assert_eq!(denied.status, 404);
    let membership = format!("/v1/users/{recruiter_id}/memberships");
    let grant = run
        .call(
            "grant the panelist interview read access",
            owner,
            Method::PUT,
            &membership,
            Request::json(json!([{"business_unit_id":engineering,"role":"hiring_manager"}])),
        )
        .await;
    assert_eq!(grant.status, 200);
    let locked = run
        .call(
            "protect the peer draft",
            interviewer,
            Method::GET,
            &synthesis,
            Request::default(),
        )
        .await;
    assert_eq!(locked.status, 200, "{}", locked.body);
    assert_eq!(locked.body, json!({"locked":true}));
    let restore = run
        .call(
            "restore the interviewer role",
            owner,
            Method::PUT,
            &membership,
            Request::json(json!([{"business_unit_id":engineering,"role":"interviewer"}])),
        )
        .await;
    assert_eq!(restore.status, 200);
    let submitted = run.call(
        "the interviewer submits a final scorecard", interviewer, Method::POST, &format!("{stage_path}/scorecard"),
        Request::json(json!({"ratings":[{"attribute_id":attribute,"rating":"yes"}],"recommendation":"yes","notes":"Interview evidence"})),
    ).await;
    assert_eq!(submitted.status, 201);
    let locked = run
        .call(
            "the owner on the panel sees only status before submitting",
            owner,
            Method::GET,
            &format!("{application_path}/scorecards"),
            Request::default(),
        )
        .await;
    assert_eq!(locked.status, 200);
    assert_eq!(locked.body["stages"][0]["locked"], true);
    assert!(!locked.body.to_string().contains("Interview evidence"));
    let denied = run
        .call(
            "the organization-wide key cannot read evaluation content",
            admin,
            Method::GET,
            &format!("{application_path}/scorecards"),
            Request::default(),
        )
        .await;
    assert_eq!(denied.status, 403);
    let unlocked = run.call(
        "the owner's final submission unlocks the panel", owner, Method::POST, &format!("{stage_path}/scorecard"),
        Request::json(json!({"ratings":[{"attribute_id":attribute,"rating":"strong_yes"}],"recommendation":"strong_yes"})),
    ).await;
    assert_eq!(unlocked.status, 201);
    assert_eq!(
        unlocked.body["stages"][0]["submissions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let requests = run
        .call(
            "the interviewer lists their own submitted scorecard",
            interviewer,
            Method::GET,
            &format!("/v1/business-units/{engineering}/scorecard-requests?status=submitted"),
            Request::default(),
        )
        .await;
    assert_eq!(requests.status, 200);
    assert_eq!(requests.body["items"].as_array().unwrap().len(), 1);

    // Compliance export packs (ATS-002 S10): `fcra` is no pack in either edition. The two packs
    // themselves differ by design: the Community build answers `403 enterprise-feature`.
    let fcra = run
        .call(
            "the owner asks for the fcra pack",
            owner,
            Method::POST,
            "/v1/compliance-exports",
            Request::json(json!({
                "pack": "fcra",
                "from": "2026-01-01T00:00:00Z",
                "to": "2026-02-01T00:00:00Z",
            })),
        )
        .await;
    assert_eq!(fcra.status, 422, "{}", fcra.body);
    // MCP keys and `/mcp` (ATS-014 S1). Job bodies inside a tool's text carry timestamps, so
    // the tool calls here are refused ones.
    let mcp_key = run
        .call(
            "the owner creates an MCP key",
            owner,
            Method::POST,
            "/v1/me/mcp-keys",
            Request::json(json!({
                "name": "Parity agent",
                "expires_at": (jiff::Timestamp::now() + jiff::SignedDuration::from_hours(24))
                    .to_string(),
                "current_password": OWNER_PASSWORD,
            })),
        )
        .await;
    assert_eq!(mcp_key.status, 201, "{}", mcp_key.body);
    let mcp_key_id = id(&mcp_key.body["id"]);
    let mcp_key = mcp_key.body["key"]
        .as_str()
        .expect("the full key")
        .to_owned();
    let agent = As::Key(&mcp_key);
    for (title, method, params) in [
        (
            "the MCP client initializes",
            "initialize",
            json!({ "protocolVersion": "2025-11-25" }),
        ),
        ("the MCP client pings", "ping", json!({})),
        ("the MCP client lists the tools", "tools/list", json!({})),
        (
            "the MCP client asks for more jobs than a page holds",
            "tools/call",
            json!({ "name": "ats_list_open_jobs", "arguments": { "limit": 51 } }),
        ),
        (
            "the MCP client calls an unknown tool",
            "tools/call",
            json!({ "name": "ats_drop_database" }),
        ),
    ] {
        let answer = run
            .call(
                title,
                agent,
                Method::POST,
                "/mcp",
                Request {
                    without_origin: true,
                    ..Request::json(json!({
                        "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
                    }))
                },
            )
            .await;
        assert_eq!(answer.status, 200, "{}", answer.body);
    }
    let revoked = run
        .call(
            "the owner revokes the MCP key",
            owner,
            Method::DELETE,
            &format!("/v1/me/mcp-keys/{mcp_key_id}"),
            Request::default(),
        )
        .await;
    assert_eq!(revoked.status, 204, "{}", revoked.body);

    // Signed webhooks (ATS-014 S2). Disabled, so no event is ever sent from a parity run.
    let endpoint = run
        .call(
            "the owner creates a webhook endpoint",
            owner,
            Method::POST,
            "/v1/webhook-endpoints",
            Request::json(json!({
                "url": "https://hooks.example.com/veytor",
                "events": ["job.approval_requested"],
                "enabled": false,
            })),
        )
        .await;
    assert_eq!(endpoint.status, 201, "{}", endpoint.body);
    matching_and_talent_search(
        &mut run,
        owner,
        &engineering,
        &job,
        &id(&application.body["id"]),
        &candidate,
    )
    .await;
    started_screening(&mut run, owner, &engineering).await;
    scheduling_link(
        &mut run,
        owner,
        &binary.database_url,
        &owner_id,
        &engineering,
        &job,
    )
    .await;
    // Last: it fills the job's opening.
    let accepted_offer = run
        .call(
            "the candidate accepts the offer",
            As::Anonymous,
            Method::POST,
            "/v1/offers/current/accept",
            Request {
                offer_token: Some(offer_token),
                ..Request::json(json!({
                    "signature_name": "Carla Souza",
                    "letter_sha256": read_offer.body["letter"]["sha256"],
                    "disclosure_version": read_offer.body["disclosure"]["version"],
                    "disclosure_sha256": read_offer.body["disclosure"]["sha256"],
                    "agree_to_electronic_signature": true,
                }))
            },
        )
        .await;
    assert_eq!(accepted_offer.status, 200, "{}", accepted_offer.body);
    // Stops the server.
    run.server = None;
    run.out
}

#[cfg(test)]
mod tests {
    use super::cookie_value;

    #[test]
    fn both_cookies_of_one_response_are_kept() {
        let headers = vec![
            "__Host-veytor_session=s3ss; Path=/; Secure; HttpOnly".to_owned(),
            "__Host-veytor_portal=p0rt; Path=/; Secure; HttpOnly".to_owned(),
        ];
        assert_eq!(
            cookie_value(&headers, "__Host-veytor_session").as_deref(),
            Some("s3ss")
        );
        assert_eq!(
            cookie_value(&headers, "__Host-veytor_portal").as_deref(),
            Some("p0rt")
        );
    }

    #[test]
    fn a_cleared_cookie_has_no_value_and_names_match_exactly() {
        let headers = vec![
            "__Host-veytor_session=; Max-Age=0; Path=/".to_owned(),
            "__Host-veytor_session_other=x; Path=/".to_owned(),
        ];
        assert_eq!(cookie_value(&headers, "__Host-veytor_session"), None);
    }
}
