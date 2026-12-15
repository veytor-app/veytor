//! Helpers for the team, invitation, and password reset tests.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::email::{
    BoxFuture, EmailError, EmailSender, Mailbox, OutboundEmail, RecordingEmailSender, SentEmail,
    SmtpSender,
};
use ats_core::ids::{OrganizationId, UserId};
use ats_core::testing::mailpit::{Mailpit, MailpitMessage};
use serde_json::{Value, json};

use super::{AuthApp, ORIGIN, TestResponse};

/// How long a test waits for a message to reach Mailpit.
pub const MAIL_WAIT: Duration = Duration::from_secs(10);
pub const OWNER_EMAIL: &str = "owner@example.com";
pub const OWNER_PASSWORD: &str = "owner password long";

/// Sends through this worktree's Mailpit and remembers the `Message-ID` and recipient of every
/// message, so a test finds exactly its own messages by ID.
pub struct MailpitSender {
    inner: SmtpSender,
    pub mailpit: Mailpit,
    sent: Mutex<Vec<(String, String)>>,
}

impl MailpitSender {
    pub fn new() -> Arc<Self> {
        let mailpit = Mailpit::from_env();
        let from = Mailbox::with_name("no-reply@veytor.test", "Veytor").unwrap();
        Arc::new(Self {
            inner: SmtpSender::new(&mailpit.smtp_settings(), from).unwrap(),
            mailpit,
            sent: Mutex::new(Vec::new()),
        })
    }

    /// The `(Message-ID, recipient)` of every message sent so far, oldest first.
    pub fn sent(&self) -> Vec<(String, String)> {
        self.sent.lock().unwrap().clone()
    }

    /// The last message sent, read back from Mailpit by its `Message-ID`.
    pub async fn last(&self) -> MailpitMessage {
        let (message_id, _) = self.sent().pop().expect("a message was sent");
        self.mailpit
            .find_by_message_id(&message_id, MAIL_WAIT)
            .await
    }
}

impl EmailSender for MailpitSender {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            let to = email.to()[0].address().to_owned();
            let sent = self.inner.send(email).await?;
            self.sent
                .lock()
                .unwrap()
                .push((sent.message_id.clone(), to));
            Ok(sent)
        })
    }
}

/// The token of the link to `path` in a message body: the part after `#token=`. Checks that the
/// link is on the public origin and that the token is only in the fragment.
pub fn link_token(text: &str, path: &str) -> String {
    let text = text.replace("\r\n", "\n").replace("=\n", "");
    let prefix = format!("{ORIGIN}{path}#token=");
    let line = text
        .lines()
        .find(|line| line.trim().starts_with(&prefix))
        .unwrap_or_else(|| panic!("no {prefix} link in:\n{text}"));
    let token = line.trim()[prefix.len()..].to_owned();
    assert_eq!(token.len(), 43, "a 32-byte base64url token: {line}");
    assert!(!line.contains('?'), "no query string: {line}");
    token
}

/// The invitation token of the last message a recording sender stored.
pub fn recorded_token(sender: &RecordingEmailSender, path: &str) -> String {
    let sent = sender.sent();
    let last = sent.last().expect("a message was sent");
    link_token(last.email.text_body(), path)
}

/// An organization made by the bootstrap command, with its owner signed in.
pub struct Org {
    pub id: OrganizationId,
    pub slug: String,
    pub unit: ats_core::ids::BusinessUnitId,
    pub owner: UserId,
    pub owner_token: String,
}

/// Bootstraps `slug` with its owner and signs the owner in.
pub async fn org(app: &AuthApp, slug: &str) -> Org {
    let created = app.bootstrap(slug, OWNER_EMAIL, OWNER_PASSWORD).await;
    let owner_token =
        super::session_for(&app.pool, created.organization_id, created.owner_id).await;
    Org {
        id: created.organization_id,
        slug: slug.to_owned(),
        unit: created.business_unit_id,
        owner: created.owner_id,
        owner_token,
    }
}

/// `POST /v1/invitations`.
pub async fn invite(
    app: &AuthApp,
    token: &str,
    email: &str,
    role: &str,
    memberships: Value,
) -> TestResponse {
    super::call(
        &app.router,
        "POST",
        "/v1/invitations",
        token,
        Some(json!({ "email": email, "org_role": role, "memberships": memberships })),
    )
    .await
}

/// A public `POST` with the public `Origin` and no session.
pub async fn public_post(app: &AuthApp, uri: &str, body: Value) -> TestResponse {
    super::send(
        &app.router,
        super::session_request("POST", uri, None, Some(&body)),
    )
    .await
}

/// `POST /v1/invitations/accept` with the public `Origin`.
pub async fn accept(app: &AuthApp, token: &str, name: &str, password: &str) -> TestResponse {
    public_post(
        app,
        "/v1/invitations/accept",
        json!({ "token": token, "display_name": name, "password": password }),
    )
    .await
}

/// `POST /v1/invitations/lookup` with the public `Origin`.
pub async fn lookup(app: &AuthApp, token: &str) -> TestResponse {
    public_post(app, "/v1/invitations/lookup", json!({ "token": token })).await
}

/// Asserts a Problem Details response of `slug` with `status`.
pub fn assert_problem(response: &TestResponse, status: u16, slug: &str) {
    assert_eq!(response.status, status, "{}", response.text);
    assert_eq!(
        response.json()["type"],
        format!("urn:talvoro:problem:{slug}"),
        "{}",
        response.text
    );
}

/// The `code` of every `validation-failed` error.
pub fn error_codes(response: &TestResponse) -> Vec<String> {
    assert_problem(response, 422, "validation-failed");
    response.json()["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|error| error["code"].as_str().unwrap_or("-").to_owned())
        .collect()
}

// ---------------------------------------------------------------------------------------------
// An email double that holds chosen sends (spec S8a item 14).

/// One message the double received, in the order it arrived.
#[derive(Debug, Clone)]
pub struct Received {
    pub to: String,
    pub subject: String,
    pub text: String,
    pub idempotency_key: String,
}

impl Received {
    /// The invitation token of this message's link.
    pub fn token(&self) -> String {
        link_token(&self.text, ats_core::auth::invitations::ACCEPT_PATH)
    }
}

/// What the test decides for a held send.
enum Release {
    Deliver,
    Fail,
}

struct Hold {
    held: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<Release>,
}

/// The test's side of a held send.
pub struct HeldSend {
    held: Option<tokio::sync::oneshot::Receiver<()>>,
    release: tokio::sync::oneshot::Sender<Release>,
}

impl HeldSend {
    /// Returns once the double holds the send: a signal, never a sleep.
    pub async fn held(&mut self) {
        if let Some(held) = self.held.take() {
            held.await.expect("the double holds the send");
        }
    }

    /// Delivers the held send, as a provider that accepts it.
    pub fn deliver(self) {
        let _ = self.release.send(Release::Deliver);
    }

    /// Fails the held send, as an unavailable provider.
    pub fn fail(self) {
        let _ = self.release.send(Release::Fail);
    }
}

/// Records every send it receives, holds the next sends the test names until the test releases
/// them, and delivers every other send at once. `fail_all` makes it an unavailable provider.
#[derive(Default)]
pub struct HoldingSender {
    inner: RecordingEmailSender,
    received: Mutex<Vec<Received>>,
    holds: Mutex<std::collections::VecDeque<Hold>>,
    failing: std::sync::atomic::AtomicBool,
}

impl HoldingSender {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Holds the next send that has not yet been given a hold.
    pub fn hold_next(&self) -> HeldSend {
        let (held_tx, held_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        self.holds.lock().unwrap().push_back(Hold {
            held: held_tx,
            release: release_rx,
        });
        HeldSend {
            held: Some(held_rx),
            release: release_tx,
        }
    }

    /// Every send received so far, held or not, delivered or not.
    pub fn received(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    /// Makes every later send fail as an unavailable provider.
    pub fn fail_all(&self, failing: bool) {
        self.failing
            .store(failing, std::sync::atomic::Ordering::SeqCst);
    }
}

impl EmailSender for HoldingSender {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            self.received.lock().unwrap().push(Received {
                to: email.to()[0].address().to_owned(),
                subject: email.subject().to_owned(),
                text: email.text_body().to_owned(),
                idempotency_key: email.idempotency_key().as_str().to_owned(),
            });
            let hold = self.holds.lock().unwrap().pop_front();
            if let Some(hold) = hold {
                let _ = hold.held.send(());
                match hold.release.await {
                    Ok(Release::Deliver) => {}
                    Ok(Release::Fail) | Err(_) => return Err(EmailError::Unavailable),
                }
            } else if self.failing.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(EmailError::Unavailable);
            }
            self.inner.send(email).await
        })
    }
}
