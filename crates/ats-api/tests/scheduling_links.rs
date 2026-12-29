//! Scheduling links over HTTP, their invitation, the end of links after a contact change, the
//! sweep, and the booking page's state (interview scheduling spec §7.4, §7.5).

mod common;
#[path = "../../ats-core/tests/email_support/mod.rs"]
mod email_support;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ats_core::ai::Clock;
use ats_core::auth::OrgRole;
use ats_core::email::{
    BoxFuture, EmailError, EmailSender, Mailbox, OutboundEmail, RecordingEmailSender, SentEmail,
    SmtpSender,
};
use ats_core::ids::{BusinessUnitId, OrganizationId, SchedulingLinkId, UserId};
use ats_core::queue::SchedulingInvitationInput;
use ats_core::scheduling::booking::delivery::{self, Outcome, Settings};
use ats_core::scheduling::booking::link::{LinkToken, SchedulingLinkKey};
use ats_core::scheduling::booking::{access, sweep};
use ats_core::testing;
use ats_core::testing::mailpit::Mailpit;
use ats_workers::scheduling::InvitationProducer;
use axum::Router;
use serde_json::{Value, json};
use uuid::Uuid;

use common::{AuthApp, TestResponse, call};
use email_support::{Fixture, MockResend};

/// The key of the test state (`AppState::new`).
const LINK_KEY: [u8; 32] = [0x43; 32];
const LOCK: Duration = Duration::from_secs(5);

struct World {
    app: AuthApp,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    token: String,
    sender: Arc<RecordingEmailSender>,
}

/// One application and its candidate.
struct Applied {
    application: Uuid,
    candidate: Uuid,
}

impl World {
    async fn new() -> Self {
        let sender = Arc::new(RecordingEmailSender::new());
        let app = AuthApp::with_email(sender.clone()).await;
        // Verification reads the database clock, so the application's clock starts there too.
        let now = jiff::Timestamp::now();
        app.clock.set(now);
        let (org, unit, owner, token) = tenant(&app, "links").await;
        Self {
            app,
            org,
            unit,
            owner,
            token,
            sender,
        }
    }

    async fn applied(&self, email: Option<&str>) -> Applied {
        applied(&self.app, self.org, self.unit, self.owner, email).await
    }

    fn uri(&self, rest: &str) -> String {
        format!("/v1/business-units/{}/{rest}", self.unit.as_uuid())
    }

    async fn call(&self, method: &str, rest: &str, body: Option<Value>) -> TestResponse {
        call(&self.app.router, method, &self.uri(rest), &self.token, body).await
    }

    async fn create(&self, applied: &Applied) -> TestResponse {
        self.call(
            "POST",
            &format!("applications/{}/scheduling-links", applied.application),
            Some(self.request("Technical interview")),
        )
        .await
    }

    fn request(&self, title: &str) -> Value {
        json!({ "interviewer_user_id": self.owner.as_uuid(), "title": title, "duration_minutes": 45 })
    }

    /// A created link's ID.
    async fn link(&self, applied: &Applied) -> String {
        let created = self.create(applied).await;
        assert_eq!(created.status, 201, "{}", created.text);
        created.json()["id"].as_str().unwrap().to_owned()
    }

    /// The insert of a confirmed interview of `link` that started `ago`.
    fn booking(&self, link: &str, ago: &str) -> String {
        format!(
            "INSERT INTO scheduled_events (id, organization_id, business_unit_id, job_id,
                 application_id, link_id, candidate_id, interviewer_user_id, provider,
                 provider_account_id, starts_at, ends_at, blocked_range, interviewer_time_zone,
                 candidate_time_zone, status, calendar_sync, sync_operation, reminder_channel,
                 confirmation_delivery, booked_at)
             SELECT gen_random_uuid(), organization_id, business_unit_id, job_id, application_id,
                 id, candidate_id, '{}', 'google', 'account', t, t + interval '45 minutes',
                 tstzrange(t, t + interval '45 minutes'), 'Etc/UTC', 'Europe/Lisbon', 'confirmed',
                 'pending', 'create', 'email', 'skipped', now()
             FROM scheduling_links,
                 LATERAL (SELECT date_bin('15 minutes', now() - interval '{ago}',
                     timestamptz '2000-01-01 00:00:00+00') AS t) AS slot
             WHERE id = '{link}'",
            self.owner.as_uuid()
        )
    }

    async fn resend(&self, link: &str) -> TestResponse {
        self.call(
            "POST",
            &format!("scheduling-links/{link}/resend"),
            Some(json!({})),
        )
        .await
    }

    async fn share(&self, link: &str) -> TestResponse {
        self.call("POST", &format!("scheduling-links/{link}/share"), None)
            .await
    }

    async fn patch_candidate(&self, applied: &Applied, body: Value) {
        let patched = self
            .call(
                "PATCH",
                &format!("candidates/{}", applied.candidate),
                Some(body),
            )
            .await;
        assert_eq!(patched.status, 200, "{}", patched.text);
    }

    async fn deliver(&self, link: &str) -> Outcome {
        self.deliver_with(self.sender.clone(), link).await
    }

    async fn deliver_with(&self, sender: Arc<dyn EmailSender>, link: &str) -> Outcome {
        delivery::deliver(&self.app.pool, &self.settings(sender), self.input(link))
            .await
            .expect("deliver")
    }

    /// A delivery during which `meanwhile` commits, after the claim and before the send.
    async fn deliver_after(
        &self,
        link: &str,
        meanwhile: impl Future<Output = ()> + Send,
    ) -> Outcome {
        let settings = self.settings(self.sender.clone());
        delivery::deliver_after_claim(&self.app.pool, &settings, self.input(link), meanwhile)
            .await
            .expect("deliver")
    }

    fn settings(&self, sender: Arc<dyn EmailSender>) -> Settings {
        Settings {
            sender,
            public_origin: common::ORIGIN.to_owned(),
            link_key: SchedulingLinkKey::new(LINK_KEY),
            lock_timeout: LOCK,
            monotonic: Arc::new(Instant::now),
            messaging: None,
        }
    }

    fn input(&self, link: &str) -> SchedulingInvitationInput {
        SchedulingInvitationInput {
            organization_id: self.org.as_uuid(),
            link_id: link.parse().unwrap(),
        }
    }

    async fn scalar(&self, sql: &str) -> String {
        testing::system_scalar(&self.app.pool, sql)
            .await
            .expect("a value")
    }

    async fn execute(&self, sql: &str) {
        testing::system_execute(&self.app.pool, sql).await;
    }

    async fn execute_owned(&self, sql: String) {
        self.execute(&sql).await;
    }

    /// The link's delivery, and whether a digest of its recipient is stored.
    async fn delivery(&self, link: &str) -> (String, bool) {
        let delivery = self
            .scalar(&format!(
                "SELECT invitation_delivery FROM scheduling_links WHERE id = '{link}'"
            ))
            .await;
        let digest = self
            .scalar(&format!(
                "SELECT (sent_to_digest IS NOT NULL)::text FROM scheduling_links WHERE id = '{link}'"
            ))
            .await;
        (delivery, digest == "true")
    }

    async fn queued(&self) -> i64 {
        self.scalar(
            "SELECT count(*)::text FROM underway.task
             WHERE task_queue_name = 'scheduling.invitation'",
        )
        .await
        .parse()
        .unwrap()
    }

    /// The invitations sent, without the notices a contact change sends through the same
    /// sender.
    fn invitations(&self) -> Vec<String> {
        self.sender
            .sent()
            .iter()
            .filter(|sent| sent.email.text_body().contains("/schedule/open#token="))
            .map(|sent| sent.email.text_body().to_owned())
            .collect()
    }

    /// The token of the newest invitation.
    fn mailed_token(&self) -> String {
        token_of(self.invitations().last().expect("an invitation"))
    }
}

fn token_of(text: &str) -> String {
    let after = text.split("/schedule/open#token=").nth(1).expect("a link");
    after.split_whitespace().next().expect("a token").to_owned()
}

/// An organization with one unit and an owner who can be booked, and the owner's session.
async fn tenant(app: &AuthApp, slug: &str) -> (OrganizationId, BusinessUnitId, UserId, String) {
    let (org, unit) = testing::create_organization(&app.pool, slug).await;
    let owner = testing::insert_user(
        &app.pool,
        org,
        &format!("owner@{slug}.example"),
        OrgRole::Owner,
        None,
    )
    .await;
    for statement in [
        format!(
            "INSERT INTO scheduling_preferences (organization_id, user_id, time_zone,
                 weekly_hours, revision, updated_at)
             VALUES ('{0}', '{1}', 'Etc/UTC', '{{\"mon\":[{{\"start\":\"09:00\",\"end\":\"17:00\"}}]}}',
                 1, now())",
            org.as_uuid(),
            owner.as_uuid()
        ),
        format!(
            "INSERT INTO calendar_connections (id, organization_id, user_id, provider,
                 provider_account_id, refresh_token, granted_scopes, status, revision,
                 token_version, created_at, updated_at)
             VALUES (gen_random_uuid(), '{0}', '{1}', 'google', 'account-{1}', '\\x00', '{{}}',
                 'active', 1, 1, now(), now())",
            org.as_uuid(),
            owner.as_uuid()
        ),
    ] {
        testing::system_execute(&app.pool, &statement).await;
    }
    let token = testing::insert_session(&app.pool, org, owner, jiff::Timestamp::now())
        .await
        .cookie_value()
        .to_owned();
    (org, unit, owner, token)
}

async fn applied(
    app: &AuthApp,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    email: Option<&str>,
) -> Applied {
    let now = jiff::Timestamp::now();
    let unique = Uuid::new_v4().simple().to_string();
    let candidate = testing::insert_candidate(
        &app.pool,
        org,
        unit,
        owner,
        "Ana Souza",
        &format!("{unique}@example.com"),
        now,
    )
    .await;
    let email = email.map_or_else(|| "NULL".to_owned(), |email| format!("'{email}'"));
    testing::system_execute(
        &app.pool,
        &format!(
            "UPDATE candidates SET email = {email}, linkedin_url = 'https://www.linkedin.com/in/{unique}'
             WHERE id = '{}'",
            candidate.as_uuid()
        ),
    )
    .await;
    let fixture =
        testing::pipeline::insert_application(&app.pool, org, unit, candidate, owner, now).await;
    Applied {
        application: fixture.application_id,
        candidate: candidate.as_uuid(),
    }
}

/// What an erasure does to the candidate.
fn erase(candidate: Uuid) -> String {
    format!(
        "UPDATE candidates SET anonymized_at = now(), full_name = NULL, email = NULL,
             linkedin_url = NULL
         WHERE id = '{candidate}'"
    )
}

/// `GET /v1/scheduling/current` with `token`.
async fn state_of(router: &Router, token: &str) -> TestResponse {
    let mut request = common::session_request("GET", "/v1/scheduling/current", None, None);
    let value = format!("Scheduling {token}").parse().expect("a header");
    request.headers_mut().insert("authorization", value);
    common::send(router, request).await
}

/// The members of a refusal that do not name the request.
fn refusal(response: &TestResponse) -> Value {
    let mut body = response.json();
    let members = body.as_object_mut().expect("a problem");
    members.remove("trace_id");
    body
}

#[tokio::test]
async fn an_invitation_opens_the_booking_page_and_a_resend_replaces_it() {
    let world = World::new().await;
    let applied = world.applied(Some("ana@example.com")).await;
    let created = world.create(&applied).await;
    assert_eq!(created.status, 201, "{}", created.text);
    let link = created.json()["id"].as_str().unwrap().to_owned();
    assert_eq!(created.json()["status"], "open");
    assert_eq!(created.json()["invitation_channel"], "email");
    assert_eq!(created.json()["invitation_delivery"], "pending");
    assert_eq!(created.json()["link_version"], 1);
    assert_eq!(world.queued().await, 1);

    assert_eq!(world.deliver(&link).await, Outcome::Sent);
    assert_eq!(world.delivery(&link).await, ("sent".to_owned(), true));
    let sent = world.sender.sent();
    assert_eq!(sent[0].email.to()[0].address(), "ana@example.com");
    assert_eq!(
        sent[0].email.idempotency_key().as_str(),
        format!("scheduling-invitation.{link}.1")
    );
    let first = world.mailed_token();

    let state = state_of(&world.app.router, &first).await;
    assert_eq!(state.status, 200, "{}", state.text);
    let body = state.json();
    assert_eq!(body["status"], "open");
    assert_eq!(body["interview"]["title"], "Technical interview");
    assert_eq!(body["interview"]["duration_minutes"], 45);
    assert_eq!(body["reminder_channels"][0]["channel"], "email");
    assert_eq!(body["booking"], Value::Null);
    assert_eq!(body["reschedules_left"], 3);
    assert!(!state.text.contains("owner@"), "{}", state.text);

    let resent = world.resend(&link).await;
    assert_eq!(resent.status, 200, "{}", resent.text);
    assert_eq!(resent.json()["link_version"], 2);
    assert_eq!(state_of(&world.app.router, &first).await.status, 401);
    assert_eq!(world.deliver(&link).await, Outcome::Sent);
    let second = world.mailed_token();
    assert_eq!(state_of(&world.app.router, &second).await.status, 200);
    assert_eq!(world.deliver(&link).await, Outcome::Nothing);

    let audited = "SELECT string_agg(action, ',' ORDER BY action) FROM audit_logs
        WHERE action LIKE 'scheduling.%'";
    assert_eq!(
        world.scalar(audited).await,
        "scheduling.invitation_sent,scheduling.invitation_sent,scheduling.link_created,scheduling.link_resent"
    );
    let free_text = "SELECT count(*)::text FROM audit_logs
        WHERE details::text ILIKE '%Technical interview%' OR details::text ILIKE '%Ana%'";
    assert_eq!(world.scalar(free_text).await, "0");
}

/// Keeps every key it is handed, and delivers a repeated key once.
#[derive(Default)]
struct Idempotent {
    keys: Mutex<Vec<String>>,
    delivered: Mutex<HashSet<String>>,
    /// Loses the answer of the next send after delivering it.
    lose_answer: Mutex<bool>,
    inner: RecordingEmailSender,
}

impl EmailSender for Idempotent {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            let key = email.idempotency_key().as_str().to_owned();
            self.keys.lock().unwrap().push(key.clone());
            let new = self.delivered.lock().unwrap().insert(key);
            let message_id = email.message_id().unwrap_or_default().to_owned();
            if new {
                self.inner.send(email).await?;
            }
            if std::mem::take(&mut *self.lose_answer.lock().unwrap()) {
                return Err(EmailError::Unavailable);
            }
            Ok(SentEmail { message_id })
        })
    }
}

#[tokio::test]
async fn two_attempts_of_one_issuance_share_a_key_and_a_resend_has_a_new_one() {
    let world = World::new().await;
    let applied = world.applied(Some("ana@example.com")).await;
    let link = world.link(&applied).await;
    let sender = Arc::new(Idempotent::default());
    *sender.lose_answer.lock().unwrap() = true;
    assert_eq!(
        world.deliver_with(sender.clone(), &link).await,
        Outcome::Retry
    );
    assert_eq!(
        world.deliver_with(sender.clone(), &link).await,
        Outcome::Sent
    );
    assert_eq!(sender.inner.sent().len(), 1);

    assert_eq!(world.resend(&link).await.status, 200);
    assert_eq!(
        world.deliver_with(sender.clone(), &link).await,
        Outcome::Sent
    );
    assert_eq!(sender.inner.sent().len(), 2);
    let keys = sender.keys.lock().unwrap().clone();
    assert_eq!(keys[0], keys[1]);
    assert_ne!(keys[1], keys[2]);
    let newest = token_of(sender.inner.sent()[1].email.text_body());
    assert_eq!(state_of(&world.app.router, &newest).await.status, 200);
}

/// Resend refuses a reused key with another payload, so a retry must post the bytes of the first
/// attempt, or a delivered invitation can end `failed`.
#[tokio::test]
async fn a_retried_invitation_posts_the_same_request() {
    let world = World::new().await;
    let applied = world.applied(Some("ana@example.com")).await;
    let link = world.link(&applied).await;
    let attempt = async |status: u16| {
        let mock = MockResend::start(Fixture {
            status,
            headers: Default::default(),
            body: json!({}),
        })
        .await;
        let outcome = world
            .deliver_with(Arc::new(email_support::sender(&mock)), &link)
            .await;
        (outcome, mock.requests().remove(0))
    };
    let message_id = |body: &[u8]| {
        let body: Value = serde_json::from_slice(body).unwrap();
        body["headers"]["Message-ID"].clone()
    };

    let (outcome, lost) = attempt(500).await;
    assert_eq!(outcome, Outcome::Retry);
    let (outcome, retried) = attempt(200).await;
    assert_eq!(outcome, Outcome::Sent);
    assert_eq!(lost.body, retried.body);

    // A resend is another message.
    assert_eq!(world.resend(&link).await.status, 200);
    let (_, resent) = attempt(200).await;
    assert_ne!(
        resent.header("idempotency-key"),
        retried.header("idempotency-key")
    );
    assert_ne!(message_id(&resent.body), message_id(&retried.body));
}

#[tokio::test]
async fn a_send_stops_after_five_attempts() {
    let world = World::new().await;
    let applied = world.applied(Some("ana@example.com")).await;
    let link = world.link(&applied).await;
    for attempt in 1..=5 {
        world.sender.fail_next(EmailError::Unavailable);
        let expected = if attempt < 5 {
            Outcome::Retry
        } else {
            Outcome::Failed
        };
        assert_eq!(world.deliver(&link).await, expected, "attempt {attempt}");
    }
    assert_eq!(world.delivery(&link).await, ("failed".to_owned(), false));
    assert_eq!(world.deliver(&link).await, Outcome::Nothing);
    assert!(world.sender.sent().is_empty());
}

#[tokio::test]
async fn the_invitation_arrives_in_mailpit_and_its_link_works() {
    struct Keeping {
        smtp: SmtpSender,
        ids: Mutex<Vec<String>>,
    }
    impl EmailSender for Keeping {
        fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
            Box::pin(async move {
                let sent = self.smtp.send(email).await?;
                self.ids.lock().unwrap().push(sent.message_id.clone());
                Ok(sent)
            })
        }
    }
    let world = World::new().await;
    let applied = world.applied(Some("ana.mailpit@example.com")).await;
    let link = world.link(&applied).await;
    let mailpit = Mailpit::from_env();
    let from = Mailbox::new("no-reply@veytor.test").unwrap();
    let sender = Arc::new(Keeping {
        smtp: SmtpSender::new(&mailpit.smtp_settings(), from).unwrap(),
        ids: Mutex::default(),
    });
    assert_eq!(
        world.deliver_with(sender.clone(), &link).await,
        Outcome::Sent
    );
    let id = sender.ids.lock().unwrap()[0].clone();
    let message = mailpit
        .find_by_message_id(&id, Duration::from_secs(10))
        .await;
    let token = token_of(&message.text);
    assert_eq!(state_of(&world.app.router, &token).await.status, 200);
}

#[tokio::test]
async fn a_candidate_without_an_email_is_never_refused() {
    let world = World::new().await;
    let applied = world.applied(None).await;
    let created = world.create(&applied).await;
    assert_eq!(created.status, 201, "{}", created.text);
    assert_eq!(created.json()["invitation_channel"], "none");
    assert_eq!(created.json()["invitation_delivery"], "no_channel");
    let link = created.json()["id"].as_str().unwrap().to_owned();
    let resent = world.resend(&link).await;
    assert_eq!(resent.status, 200, "{}", resent.text);
    assert_eq!(resent.json()["invitation_delivery"], "no_channel");
    assert_eq!(world.queued().await, 0);

    let shared = world.share(&link).await;
    assert_eq!(shared.status, 200, "{}", shared.text);
    let token = token_of(shared.json()["url"].as_str().unwrap());
    let state = state_of(&world.app.router, &token).await;
    assert_eq!(state.json()["reminder_channels"][0]["channel"], "none");
    for rest in [
        format!("applications/{}/scheduling-links", applied.application),
        format!("applications/{}/interviews", applied.application),
    ] {
        assert_eq!(world.call("GET", &rest, None).await.status, 200, "{rest}");
    }
    let cancelled = world
        .call("POST", &format!("scheduling-links/{link}/cancel"), None)
        .await;
    assert_eq!(cancelled.status, 200, "{}", cancelled.text);

    // After an email is added, a resend goes by email.
    let second = world.link(&applied).await;
    world
        .patch_candidate(&applied, json!({ "email": "late@example.com" }))
        .await;
    let resent = world.resend(&second).await;
    assert_eq!(resent.json()["invitation_channel"], "email");
    assert_eq!(world.deliver(&second).await, Outcome::Sent);
}

#[tokio::test]
async fn a_share_hands_over_one_link_and_ends_every_older_one() {
    let world = World::new().await;
    let applied = world.applied(Some("ana@example.com")).await;
    let link = world.link(&applied).await;
    assert_eq!(world.deliver(&link).await, Outcome::Sent);
    let mailed = world.mailed_token();
    // A second issuance waits to be sent when the share commits.
    assert_eq!(world.resend(&link).await.status, 200);

    let shared = world.share(&link).await;
    assert_eq!(shared.status, 200, "{}", shared.text);
    let body = shared.json();
    assert_eq!(body["link"]["invitation_channel"], "shared");
    assert_eq!(body["link"]["invitation_delivery"], "shared");
    let first = token_of(body["url"].as_str().unwrap());
    assert_eq!(state_of(&world.app.router, &first).await.status, 200);
    assert_eq!(state_of(&world.app.router, &mailed).await.status, 401);
    assert_eq!(world.deliver(&link).await, Outcome::Nothing);
    assert_eq!(world.sender.sent().len(), 1);
    assert_eq!(world.delivery(&link).await, ("shared".to_owned(), false));
    let audited = "SELECT actor->>'kind' FROM audit_logs WHERE action = 'scheduling.link_shared'";
    assert_eq!(world.scalar(audited).await, "user");

    let again = world.share(&link).await;
    let second = token_of(again.json()["url"].as_str().unwrap());
    assert_eq!(state_of(&world.app.router, &first).await.status, 401);
    world
        .patch_candidate(&applied, json!({ "email": "other@example.com" }))
        .await;
    assert_eq!(state_of(&world.app.router, &second).await.status, 200);

    let cancel = format!("scheduling-links/{link}/cancel");
    assert_eq!(world.call("POST", &cancel, None).await.status, 200);
    for refused in [world.share(&link).await, world.resend(&link).await] {
        assert_eq!(refused.status, 409, "{}", refused.text);
    }
    let twice = world.call("POST", &cancel, None).await;
    assert_eq!(twice.status, 409);
    assert_eq!(
        twice.json()["type"],
        "urn:talvoro:problem:scheduling-change-closed"
    );
    assert_eq!(state_of(&world.app.router, &second).await.status, 401);
}

/// Corrects the candidate's email while the message is in the sender's hands.
struct Correcting {
    router: Router,
    uri: String,
    token: String,
    inner: RecordingEmailSender,
}

impl EmailSender for Correcting {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            let patched = call(
                &self.router,
                "PATCH",
                &self.uri,
                &self.token,
                Some(json!({ "email": "corrected@example.com" })),
            )
            .await;
            assert_eq!(patched.status, 200, "{}", patched.text);
            self.inner.send(email).await
        })
    }
}

#[tokio::test]
async fn a_change_of_the_email_ends_the_link_sent_to_it() {
    let world = World::new().await;
    let applied = world.applied(Some("a@example.com")).await;
    let link = world.link(&applied).await;
    assert_eq!(world.deliver(&link).await, Outcome::Sent);
    let first = world.mailed_token();

    // The phone is not the key of an emailed link.
    world
        .patch_candidate(&applied, json!({ "phone": "+14155550123" }))
        .await;
    assert_eq!(state_of(&world.app.router, &first).await.status, 200);

    // Corrected to another address and back: the first link never works again.
    for email in ["b@example.com", "a@example.com"] {
        world
            .patch_candidate(&applied, json!({ "email": email }))
            .await;
        assert_eq!(state_of(&world.app.router, &first).await.status, 401);
    }
    assert!(!world.delivery(&link).await.1);
    assert_eq!(world.resend(&link).await.status, 200);
    assert_eq!(world.deliver(&link).await, Outcome::Sent);
    let again = world.mailed_token();
    assert_eq!(state_of(&world.app.router, &again).await.status, 200);

    // A delivery waiting when the change commits sends nothing.
    assert_eq!(world.resend(&link).await.status, 200);
    world
        .patch_candidate(&applied, json!({ "email": null }))
        .await;
    assert_eq!(world.deliver(&link).await, Outcome::Nothing);
    assert_eq!(world.delivery(&link).await.0, "recipient_changed");
    assert_eq!(world.invitations().len(), 2);
    assert_eq!(state_of(&world.app.router, &again).await.status, 401);

    // Adding a key the candidate did not have changes no link.
    let version = format!("SELECT link_version::text FROM scheduling_links WHERE id = '{link}'");
    let before = world.scalar(&version).await;
    world
        .patch_candidate(&applied, json!({ "email": "c@example.com" }))
        .await;
    assert_eq!(world.scalar(&version).await, before);
}

#[tokio::test]
async fn a_change_of_the_phone_ends_the_link_sent_by_message() {
    let world = World::new().await;
    let applied = world.applied(Some("a@example.com")).await;
    world
        .patch_candidate(&applied, json!({ "phone": "+14155550100" }))
        .await;
    let link = world.link(&applied).await;
    // As a delivery by WhatsApp left the link: sent, to a digest of the number.
    let sent_by_message = |delivery: &str| {
        format!(
            "UPDATE scheduling_links SET invitation_channel = 'whatsapp',
                 invitation_delivery = '{delivery}', sent_to_digest = sha256('n')
             WHERE id = '{link}'"
        )
    };
    let token = |version: i32| {
        LinkToken {
            link_id: SchedulingLinkId::from_uuid(link.parse().unwrap()),
            link_version: version,
        }
        .token(&SchedulingLinkKey::new(LINK_KEY))
    };
    world.execute_owned(sent_by_message("sent")).await;

    // The email is not the key of a link sent by message.
    world
        .patch_candidate(&applied, json!({ "email": "b@example.com" }))
        .await;
    assert_eq!(state_of(&world.app.router, &token(1)).await.status, 200);

    world
        .patch_candidate(&applied, json!({ "phone": "+14155550199" }))
        .await;
    assert_eq!(state_of(&world.app.router, &token(1)).await.status, 401);
    assert!(!world.delivery(&link).await.1);

    // A delivery still waiting is over too.
    world.execute_owned(sent_by_message("pending")).await;
    world
        .patch_candidate(&applied, json!({ "phone": "+14155550100" }))
        .await;
    assert_eq!(world.delivery(&link).await.0, "recipient_changed");
}

#[tokio::test]
async fn a_send_that_lost_its_claim_to_a_correction_records_nothing() {
    let world = World::new().await;
    let applied = world.applied(Some("a@example.com")).await;
    let link = world.link(&applied).await;
    let sender = Arc::new(Correcting {
        router: world.app.router.clone(),
        uri: world.uri(&format!("candidates/{}", applied.candidate)),
        token: world.token.clone(),
        inner: RecordingEmailSender::new(),
    });
    assert_eq!(
        world.deliver_with(sender.clone(), &link).await,
        Outcome::Sent
    );
    assert_eq!(
        world.delivery(&link).await,
        ("recipient_changed".to_owned(), false)
    );
    let handed = token_of(sender.inner.sent()[0].email.text_body());
    assert_eq!(state_of(&world.app.router, &handed).await.status, 401);
}

#[tokio::test]
async fn each_refused_create_says_why_and_writes_nothing() {
    let world = World::new().await;
    let applied = world.applied(Some("ana@example.com")).await;
    let uri = format!("applications/{}/scheduling-links", applied.application);

    for title in ["Engineer, men only", "Vaga apenas homens"] {
        if title.starts_with("Vaga") {
            world
                .execute(&format!(
                    "UPDATE candidates SET locale = 'pt-BR' WHERE id = '{}'",
                    applied.candidate
                ))
                .await;
        }
        let refused = world.call("POST", &uri, Some(world.request(title))).await;
        assert_eq!(refused.status, 422, "{title}: {}", refused.text);
        assert_eq!(refused.json()["errors"][0]["pointer"], "/title");
        assert_eq!(
            refused.json()["errors"][0]["code"],
            "compliance.generic.sex.preference"
        );
    }

    let nobody = world
        .scalar("SELECT count(*)::text FROM scheduling_links")
        .await;
    assert_eq!(nobody, "0");
    world
        .execute("UPDATE calendar_connections SET status = 'needs_reconnect', status_reason = 'token_revoked'")
        .await;
    let refused = world.create(&applied).await;
    assert_eq!(refused.status, 409, "{}", refused.text);
    assert_eq!(
        refused.json()["type"],
        "urn:talvoro:problem:calendar-not-connected"
    );
    assert_eq!(
        refused.json()["interviewers"][0]["eligibility"],
        "needs_reconnect"
    );
    world
        .execute("UPDATE calendar_connections SET status = 'active', status_reason = NULL")
        .await;

    let held = format!(
        "UPDATE applications SET automations_held = true WHERE id = '{}'",
        applied.application
    );
    world.execute(&held).await;
    let refused = world.create(&applied).await;
    assert_eq!(refused.status, 409, "{}", refused.text);
    assert_eq!(
        refused.json()["type"],
        "urn:talvoro:problem:application-held"
    );
    world
        .execute("UPDATE applications SET automations_held = false")
        .await;

    let link = world.link(&applied).await;
    let second = world.create(&applied).await;
    assert_eq!(second.status, 422, "{}", second.text);
    assert_eq!(second.json()["errors"][0]["code"], "scheduling.link_exists");
    assert_eq!(second.json()["existing_link_id"], link.as_str());
}

#[tokio::test]
async fn every_refused_token_gets_one_401_body() {
    let world = World::new().await;
    let share = |applied: Applied| {
        let world = &world;
        async move {
            let link = world.link(&applied).await;
            let shared = world.share(&link).await;
            (
                link,
                token_of(shared.json()["url"].as_str().unwrap()),
                applied,
            )
        }
    };
    let (_, older, older_applied) = share(world.applied(Some("v@example.com")).await).await;
    let link = world
        .scalar(&format!(
            "SELECT id::text FROM scheduling_links WHERE application_id = '{}'",
            older_applied.application
        ))
        .await;
    assert_eq!(world.share(&link).await.status, 200);
    let (cancelled_link, cancelled, _) = share(world.applied(None).await).await;
    let cancel = format!("scheduling-links/{cancelled_link}/cancel");
    assert_eq!(world.call("POST", &cancel, None).await.status, 200);
    let (expired_link, expired, _) = share(world.applied(None).await).await;
    world
        .execute(&format!(
            "UPDATE scheduling_links SET expires_at = now() - interval '1 second'
             WHERE id = '{expired_link}'"
        ))
        .await;
    let (_, erased, erased_applied) = share(world.applied(None).await).await;
    // What an erasure does to the candidate. It also cancels the link (`scheduling_booking.rs`
    // in `ats-core`); verification must refuse on the candidate alone.
    world
        .execute(&format!(
            "UPDATE candidates SET anonymized_at = now(), full_name = NULL, linkedin_url = NULL
             WHERE id = '{}'",
            erased_applied.candidate
        ))
        .await;
    let unknown = ats_core::scheduling::booking::link::LinkToken {
        link_id: ats_core::ids::SchedulingLinkId::new(),
        link_version: 1,
    }
    .token(&SchedulingLinkKey::new(LINK_KEY));

    let mut bodies = Vec::new();
    for token in [
        &unknown,
        "not-a-token",
        &older,
        &cancelled,
        &expired,
        &erased,
    ] {
        let refused = state_of(&world.app.router, token).await;
        assert_eq!(refused.status, 401, "{}", refused.text);
        bodies.push(refusal(&refused));
    }
    assert!(
        bodies.windows(2).all(|pair| pair[0] == pair[1]),
        "{bodies:?}"
    );
    assert_eq!(bodies[0]["type"], "urn:talvoro:problem:invalid-token");

    // The sweep only tidies the status.
    sweep::sweep(&world.app.pool, None, LOCK)
        .await
        .expect("sweep");
    let status = format!("SELECT status FROM scheduling_links WHERE id = '{expired_link}'");
    assert_eq!(world.scalar(&status).await, "expired");
}

#[tokio::test]
async fn a_booked_link_reads_until_a_day_after_its_interview() {
    let world = World::new().await;
    let applied = world.applied(Some("ana@example.com")).await;
    let link = world.link(&applied).await;
    let shared = world.share(&link).await;
    let token = token_of(shared.json()["url"].as_str().unwrap());
    world
        .execute(&format!(
            "UPDATE scheduling_links SET status = 'booked', expires_at = now() - interval '1 day'
             WHERE id = '{link}'"
        ))
        .await;
    world.execute(&world.booking(&link, "23 hours")).await;
    let state = state_of(&world.app.router, &token).await;
    assert_eq!(state.status, 200, "{}", state.text);
    assert_eq!(state.json()["status"], "booked");
    assert_eq!(state.json()["booking"]["time_zone"], "Europe/Lisbon");

    let interviews = format!("applications/{}/interviews", applied.application);
    let listed = world.call("GET", &interviews, None).await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    assert_eq!(
        listed.json()["items"][0]["candidate"]["full_name"],
        "Ana Souza"
    );
    let links = format!("applications/{}/scheduling-links", applied.application);
    let listed = world.call("GET", &links, None).await;
    assert_eq!(
        listed.json()["items"][0]["events"][0]["status"],
        "confirmed"
    );

    world
        .execute("UPDATE scheduled_events SET starts_at = starts_at - interval '2 hours',
             ends_at = ends_at - interval '2 hours',
             blocked_range = tstzrange(starts_at - interval '2 hours', ends_at - interval '2 hours')")
        .await;
    assert_eq!(state_of(&world.app.router, &token).await.status, 401);
    sweep::sweep(&world.app.pool, None, LOCK)
        .await
        .expect("sweep");
    let status = format!("SELECT status FROM scheduling_links WHERE id = '{link}'");
    assert_eq!(world.scalar(&status).await, "completed");
}

#[tokio::test]
async fn neither_token_is_in_any_row_response_or_log() {
    let logs = common::CapturedLogs::default();
    let _guard = logs.install();
    let world = World::new().await;
    let applied = world.applied(Some("ana@example.com")).await;
    let link = world.link(&applied).await;
    assert_eq!(world.deliver(&link).await, Outcome::Sent);
    let mailed = world.mailed_token();
    let shared = world.share(&link).await;
    assert_eq!(
        shared
            .headers
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let handed = token_of(shared.json()["url"].as_str().unwrap());
    assert_eq!(state_of(&world.app.router, &handed).await.status, 200);

    let listed = world
        .call(
            "GET",
            &format!("applications/{}/scheduling-links", applied.application),
            None,
        )
        .await;
    let export = world
        .call(
            "POST",
            &format!("candidates/{}/export", applied.candidate),
            None,
        )
        .await;
    assert!(export.status.is_success(), "{}", export.text);
    let tables: Vec<String> = serde_json::from_str(
        &world
            .scalar(
                "SELECT json_agg(format('%I.%I', schemaname, tablename))::text FROM pg_tables
                 WHERE schemaname IN ('public', 'underway')",
            )
            .await,
    )
    .unwrap();
    // Taken before the search below logs the tokens itself.
    let logged = logs.contents();
    for token in [&mailed, &handed] {
        let line = logged
            .lines()
            .find(|line| line.contains(&token[token.len() - 40..]));
        assert!(line.is_none(), "{line:?}");
    }
    for token in [&mailed, &handed] {
        // The MAC alone would do as much harm as the whole token.
        let mac = &token[token.len() - 40..];
        for table in &tables {
            let found = world
                .scalar(&format!(
                    "SELECT count(*)::text FROM {table} t WHERE t::text LIKE '%{mac}%'"
                ))
                .await;
            assert_eq!(found, "0", "{table}");
        }
        assert!(!listed.text.contains(mac));
        assert!(!export.text.contains(mac));
    }
}

#[tokio::test]
async fn a_token_reads_only_its_own_organization() {
    let world = World::new().await;
    let mine = world.applied(Some("ana@example.com")).await;
    let link = world.link(&mine).await;
    let shared = world.share(&link).await;
    let token = token_of(shared.json()["url"].as_str().unwrap());
    let (other, unit, owner, session) = tenant(&world.app, "elsewhere").await;
    let theirs = applied(&world.app, other, unit, owner, None).await;
    let foreign = call(
        &world.app.router,
        "POST",
        &format!(
            "/v1/business-units/{}/scheduling-links/{link}/share",
            unit.as_uuid()
        ),
        &session,
        None,
    )
    .await;
    assert_eq!(foreign.status, 404, "{}", foreign.text);
    assert_eq!(theirs.candidate.get_version_num(), 4);
    let state = state_of(&world.app.router, &token).await;
    assert_eq!(state.json()["organization_name"], "links");
}

#[tokio::test]
async fn the_booking_page_is_limited_per_address() {
    let world = World::new().await;
    let applied = world.applied(None).await;
    let link = world.link(&applied).await;
    let shared = world.share(&link).await;
    let token = token_of(shared.json()["url"].as_str().unwrap());
    for request in 1..=120 {
        let state = state_of(&world.app.router, &token).await;
        assert_eq!(state.status, 200, "request {request}: {}", state.text);
    }
    let limited = state_of(&world.app.router, &token).await;
    assert_eq!(limited.status, 429, "{}", limited.text);
}

/// ADR 0023 A6: what commits between the claim and the send stops the message.
#[tokio::test]
async fn a_claimed_invitation_is_not_sent_once_something_changed() {
    let world = World::new().await;
    let claim = |link: &str| {
        format!(
            "SELECT (claim_token IS NULL AND claimed_until IS NULL)::text
             FROM scheduling_links WHERE id = '{link}'"
        )
    };

    let corrected = world.applied(Some("a@example.com")).await;
    let link = world.link(&corrected).await;
    let change = world.patch_candidate(&corrected, json!({ "email": "b@example.com" }));
    assert_eq!(world.deliver_after(&link, change).await, Outcome::Nothing);
    assert_eq!(
        world.delivery(&link).await,
        ("recipient_changed".to_owned(), false)
    );

    let shared = world.applied(Some("c@example.com")).await;
    let link = world.link(&shared).await;
    let share = async { assert_eq!(world.share(&link).await.status, 200) };
    assert_eq!(world.deliver_after(&link, share).await, Outcome::Nothing);
    assert_eq!(world.delivery(&link).await, ("shared".to_owned(), false));

    let cancelled = world.applied(Some("d@example.com")).await;
    let link = world.link(&cancelled).await;
    let cancel = format!("scheduling-links/{link}/cancel");
    let cancelling = async {
        assert_eq!(world.call("POST", &cancel, None).await.status, 200);
    };
    assert_eq!(
        world.deliver_after(&link, cancelling).await,
        Outcome::Nothing
    );
    assert_eq!(world.scalar(&claim(&link)).await, "true");

    let erased = world.applied(Some("e@example.com")).await;
    let link = world.link(&erased).await;
    let erasing = world.execute_owned(erase(erased.candidate));
    assert_eq!(world.deliver_after(&link, erasing).await, Outcome::Nothing);
    assert_eq!(world.scalar(&claim(&link)).await, "true");

    assert!(world.invitations().is_empty());
}

impl World {
    /// `last_activity_at` and `retention_until` of the candidate.
    async fn activity(&self, applied: &Applied) -> (String, String) {
        let column = |name: &str| {
            format!(
                "SELECT {name}::text FROM candidates WHERE id = '{}'",
                applied.candidate
            )
        };
        (
            self.scalar(&column("last_activity_at")).await,
            self.scalar(&column("retention_until")).await,
        )
    }

    async fn age(&self, applied: &Applied) {
        self.execute(&format!(
            "UPDATE candidates SET last_activity_at = last_activity_at - interval '10 days',
                 retention_until = retention_until - interval '10 days'
             WHERE id = '{}'",
            applied.candidate
        ))
        .await;
    }

    async fn cancel(&self, link: &str) -> TestResponse {
        self.call("POST", &format!("scheduling-links/{link}/cancel"), None)
            .await
    }
}

#[tokio::test]
async fn a_create_and_a_resend_count_as_activity_and_a_cancel_does_not() {
    let world = World::new().await;
    let applied = world.applied(Some("ana@example.com")).await;
    world.age(&applied).await;
    let before = world.activity(&applied).await;
    let link = world.link(&applied).await;
    let created = world.activity(&applied).await;
    assert!(created.0 > before.0, "{created:?} {before:?}");
    assert!(created.1 > before.1, "{created:?} {before:?}");

    world.age(&applied).await;
    let before = world.activity(&applied).await;
    assert_eq!(world.resend(&link).await.status, 200);
    let resent = world.activity(&applied).await;
    assert!(resent.0 > before.0, "{resent:?} {before:?}");
    assert!(resent.1 > before.1, "{resent:?} {before:?}");

    world.age(&applied).await;
    let before = world.activity(&applied).await;
    assert_eq!(world.cancel(&link).await.status, 200);
    assert_eq!(world.activity(&applied).await, before);
}

#[tokio::test]
async fn a_title_that_only_warns_is_reported_and_the_link_is_created() {
    let world = World::new().await;
    let applied = world.applied(None).await;
    let uri = format!("applications/{}/scheduling-links", applied.application);
    let request = world.request("Graduates younger than 30");
    let created = world.call("POST", &uri, Some(request)).await;
    assert_eq!(created.status, 201, "{}", created.text);
    assert_eq!(
        created.json()["title_findings"][0]["rule_id"],
        "generic.age.range",
        "{}",
        created.text
    );
}

#[tokio::test]
async fn an_archived_pool_and_an_erased_candidate_are_refused() {
    let world = World::new().await;
    let pool = world
        .call(
            "POST",
            "interviewer-pools",
            Some(json!({
                "name": "Panel",
                "allocation": "round_robin",
                "member_user_ids": [world.owner.as_uuid()],
            })),
        )
        .await;
    assert_eq!(pool.status, 201, "{}", pool.text);
    let pool = pool.json()["id"].as_str().unwrap().to_owned();
    let archived = world
        .call("POST", &format!("interviewer-pools/{pool}/archive"), None)
        .await;
    assert!(archived.status.is_success(), "{}", archived.text);
    let applied = world.applied(None).await;
    let uri = format!("applications/{}/scheduling-links", applied.application);
    let request = json!({ "pool_id": pool, "title": "Panel interview", "duration_minutes": 45 });
    let refused = world.call("POST", &uri, Some(request)).await;
    assert_eq!(refused.status, 422, "{}", refused.text);

    let link = world.link(&applied).await;
    world.execute(&erase(applied.candidate)).await;
    for refused in [
        world.create(&applied).await,
        world.resend(&link).await,
        world.share(&link).await,
    ] {
        assert_eq!(refused.status, 410, "{}", refused.text);
    }
}

#[tokio::test]
async fn an_expired_link_the_sweep_has_not_reached_is_over() {
    let world = World::new().await;
    let applied = world.applied(Some("ana@example.com")).await;
    let link = world.link(&applied).await;
    world
        .execute(&format!(
            "UPDATE scheduling_links SET expires_at = now() - interval '1 second'
             WHERE id = '{link}'"
        ))
        .await;
    for refused in [world.share(&link).await, world.resend(&link).await] {
        assert_eq!(refused.status, 409, "{}", refused.text);
    }
    let again = world.create(&applied).await;
    assert_eq!(again.status, 201, "{}", again.text);
}

/// A write that settles several dead links of one application locks them by ascending ID, as
/// every writer of several links does.
#[tokio::test]
async fn a_write_settles_its_dead_links_in_id_order() {
    const LOW: &str = "00000000-0000-0000-0000-000000000001";
    const HIGH: &str = "00000000-0000-0000-0000-000000000002";
    let world = World::new().await;
    let applied = world.applied(Some("ana@example.com")).await;
    let link = world.link(&applied).await;
    let cancel = format!("scheduling-links/{link}/cancel");
    assert_eq!(world.call("POST", &cancel, None).await.status, 200);
    // The higher ID is stored first, so an unordered update locks it first.
    for (id, nth) in [(HIGH, 0), (LOW, 1)] {
        world
            .execute(&format!(
                "INSERT INTO scheduling_links
                 SELECT (jsonb_populate_record(l, jsonb_build_object(
                     'id', '{id}', 'status', 'open', 'cancel_reason', NULL,
                     'expires_at', now() - interval '1 second', 'stage_id',
                     (SELECT s.id FROM pipeline_stages s WHERE s.job_id = l.job_id
                      ORDER BY s.id = l.stage_id DESC, s.id OFFSET {nth} LIMIT 1)))).*
                 FROM scheduling_links l WHERE l.id = '{link}'"
            ))
            .await;
    }

    let mut holder = world.app.pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.as_uuid().to_string())
        .execute(&mut *holder)
        .await
        .expect("scope");
    let lock = |id: &str| format!("SELECT id FROM scheduling_links WHERE id = '{id}' FOR UPDATE");
    sqlx::query(&lock(LOW))
        .execute(&mut *holder)
        .await
        .expect("lock");
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .expect("pid");
    let meanwhile = async {
        testing::until_waiters_on(&world.app.pool, pid, 1).await;
        sqlx::query(&lock(HIGH))
            .execute(&mut *holder)
            .await
            .expect("no deadlock");
        holder.commit().await.expect("commit");
    };

    let (created, ()) = tokio::join!(world.create(&applied), meanwhile);

    assert_eq!(created.status, 201, "{}", created.text);
}

#[derive(Clone, Copy, Debug)]
enum StaffWrite {
    Cancel,
    Resend,
    Share,
}

/// Two staff writes on one link take the candidate first, so they run one after the other, in the
/// order they arrived. Each write is also the second to arrive: a write that locked the link before
/// the candidate would deadlock there.
#[tokio::test]
async fn two_staff_writes_on_one_link_run_in_one_order() {
    use StaffWrite::{Cancel, Resend, Share};

    for (first, second) in [
        (Cancel, Resend),
        (Resend, Cancel),
        (Cancel, Share),
        (Share, Cancel),
    ] {
        let world = World::new().await;
        let applied = world.applied(Some("ana@example.com")).await;
        let link = world.link(&applied).await;
        let queued = world.queued().await;

        let mut holder = world.app.pool.begin().await.expect("begin");
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(world.org.as_uuid().to_string())
            .execute(&mut *holder)
            .await
            .expect("scope");
        sqlx::query("SELECT id FROM candidates WHERE id = $1 FOR UPDATE")
            .bind(applied.candidate)
            .execute(&mut *holder)
            .await
            .expect("lock");
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *holder)
            .await
            .expect("pid");
        let write = async |write| match write {
            Cancel => world.cancel(&link).await,
            Resend => world.resend(&link).await,
            Share => world.share(&link).await,
        };
        let later = async {
            testing::until_waiters_on(&world.app.pool, pid, 1).await;
            let release = async {
                testing::until_waiters_on(&world.app.pool, pid, 2).await;
                holder.commit().await.expect("commit");
            };
            tokio::join!(write(second), release).0
        };

        let (one, two) = tokio::join!(write(first), later);

        let case = format!("{first:?} then {second:?}");
        // A cancel ends the link, so the write after it is refused.
        let refused = matches!(first, Cancel);
        assert_eq!(one.status, 200, "{case}: {}", one.text);
        let expected = if refused { 409 } else { 200 };
        assert_eq!(two.status, expected, "{case}: {}", two.text);

        let (version, delivery, invitations, action) = match (first, second) {
            (Resend, _) => (2, "pending", 1, Some("scheduling.link_resent")),
            (Share, _) => (2, "shared", 0, Some("scheduling.link_shared")),
            (Cancel, _) => (1, "pending", 0, None),
        };
        let stored = world
            .scalar(&format!(
                "SELECT concat_ws(' ', status, link_version, invitation_delivery)
                 FROM scheduling_links WHERE id = '{link}'"
            ))
            .await;
        assert_eq!(stored, format!("cancelled {version} {delivery}"), "{case}");
        assert_eq!(world.queued().await, queued + invitations, "{case}");
        let audited = world
            .scalar(
                "SELECT string_agg(action, ',' ORDER BY action) FROM audit_logs
                 WHERE action LIKE 'scheduling.link%' AND action <> 'scheduling.link_created'",
            )
            .await;
        let mut actions: Vec<&str> = action.into_iter().collect();
        actions.push("scheduling.link_cancelled");
        actions.sort_unstable();
        assert_eq!(audited, actions.join(","), "{case}");
    }
}

#[tokio::test]
async fn a_correction_leaves_a_booked_interview_and_a_resend_shows_it() {
    let world = World::new().await;
    let applied = world.applied(Some("a@example.com")).await;
    let link = world.link(&applied).await;
    assert_eq!(world.deliver(&link).await, Outcome::Sent);
    let first = world.mailed_token();
    world
        .execute(&format!(
            "UPDATE scheduling_links SET status = 'booked' WHERE id = '{link}'"
        ))
        .await;
    world.execute(&world.booking(&link, "-48 hours")).await;
    let event = "SELECT e::text FROM scheduled_events e";
    let before = world.scalar(event).await;

    world
        .patch_candidate(&applied, json!({ "email": "b@example.com" }))
        .await;
    assert_eq!(state_of(&world.app.router, &first).await.status, 401);
    assert_eq!(world.scalar(event).await, before);

    assert_eq!(world.resend(&link).await.status, 200);
    assert_eq!(world.deliver(&link).await, Outcome::Sent);
    let state = state_of(&world.app.router, &world.mailed_token()).await;
    assert_eq!(state.status, 200, "{}", state.text);
    assert_eq!(state.json()["booking"]["time_zone"], "Europe/Lisbon");
}

#[tokio::test]
async fn a_resend_of_a_booked_link_has_its_own_text_and_no_expiry() {
    let world = World::new().await;
    let applied = world.applied(Some("a@example.com")).await;
    let link = world.link(&applied).await;
    let sender = Arc::new(Idempotent::default());
    let deliver = || world.deliver_with(sender.clone(), &link);
    assert_eq!(world.resend(&link).await.status, 200);
    assert_eq!(deliver().await, Outcome::Sent);
    let open = sender.inner.sent()[0].email.text_body().to_owned();
    assert!(open.contains("Choose a time"), "{open}");
    assert!(open.contains("The link works until"), "{open}");

    world
        .execute(&format!(
            "UPDATE scheduling_links SET status = 'booked', expires_at = now() - interval '1 day'
             WHERE id = '{link}'"
        ))
        .await;
    world.execute(&world.booking(&link, "-48 hours")).await;
    assert_eq!(world.resend(&link).await.status, 200);
    assert_eq!(deliver().await, Outcome::Sent);

    let email = sender.inner.sent()[1].email.clone();
    let booked = email.text_body();
    assert!(booked.contains("Your interview is booked"), "{booked}");
    assert!(!booked.contains("Choose a time"), "{booked}");
    assert!(!booked.contains("works until"), "{booked}");
    assert!(!booked.contains("UTC"), "{booked}");
    assert_eq!(
        email.idempotency_key().as_str(),
        format!("scheduling-invitation.{link}.3.booked")
    );
    let state = state_of(&world.app.router, &token_of(booked)).await;
    assert_eq!(state.status, 200, "{}", state.text);
    assert_eq!(state.json()["status"], "booked");
}

#[tokio::test]
async fn a_phone_is_no_channel_and_its_change_leaves_a_shared_link() {
    let world = World::new().await;
    let applied = world.applied(None).await;
    world
        .patch_candidate(&applied, json!({ "phone": "+14155550100" }))
        .await;
    world
        .execute(&format!(
            "UPDATE candidates SET linkedin_url = NULL WHERE id = '{}'",
            applied.candidate
        ))
        .await;
    let created = world.create(&applied).await;
    assert_eq!(created.status, 201, "{}", created.text);
    assert_eq!(created.json()["invitation_delivery"], "no_channel");
    let link = created.json()["id"].as_str().unwrap().to_owned();
    let shared = world.share(&link).await;
    let token = token_of(shared.json()["url"].as_str().unwrap());
    world
        .patch_candidate(&applied, json!({ "phone": "+14155550199" }))
        .await;
    assert_eq!(state_of(&world.app.router, &token).await.status, 200);
}

#[tokio::test]
async fn each_version_of_a_link_has_its_own_limit() {
    let world = World::new().await;
    let applied = world.applied(None).await;
    let link = world.link(&applied).await;
    let shared = world.share(&link).await;
    let token = token_of(shared.json()["url"].as_str().unwrap());
    let named = LinkToken::verify(&SchedulingLinkKey::new(LINK_KEY), &token).expect("a token");
    let now = world.app.clock.now();
    // Spent without HTTP, where the limit per address would stop it first.
    for request in 1..=300 {
        let taken = access::take_link(&world.app.pool, named, now).await;
        assert!(taken.expect("count").is_ok(), "request {request}");
    }
    let limited = state_of(&world.app.router, &token).await;
    assert_eq!(limited.status, 429, "{}", limited.text);

    let next = world.share(&link).await;
    let token = token_of(next.json()["url"].as_str().unwrap());
    assert_eq!(state_of(&world.app.router, &token).await.status, 200);
}

#[tokio::test]
async fn the_sweep_enqueues_a_lost_invitation_once() {
    let world = World::new().await;
    let applied = world.applied(Some("ana@example.com")).await;
    let link = world.link(&applied).await;
    let queue = InvitationProducer::build(world.app.pool.clone())
        .await
        .expect("a producer");
    let sweep = || async {
        sweep::sweep(&world.app.pool, Some(&queue), LOCK)
            .await
            .expect("sweep");
    };
    world
        .execute(&format!(
            "UPDATE scheduling_links SET updated_at = now() - interval '16 minutes'
             WHERE id = '{link}'"
        ))
        .await;
    // Its task is still waiting.
    sweep().await;
    assert_eq!(world.queued().await, 1);

    world
        .execute("DELETE FROM underway.task WHERE task_queue_name = 'scheduling.invitation'")
        .await;
    sweep().await;
    assert_eq!(world.queued().await, 1);
    sweep().await;
    assert_eq!(world.queued().await, 1);
}
