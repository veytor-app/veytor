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
    arrived: tokio::sync::Notify,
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

    /// Returns once a send with this subject was received: a signal, never a sleep.
    pub async fn wait_for(&self, subject: &str) {
        loop {
            let arrived = self.arrived.notified();
            tokio::pin!(arrived);
            // Registers interest before checking, so a send in between still wakes us.
            arrived.as_mut().enable();
            if self.received().iter().any(|mail| mail.subject == subject) {
                return;
            }
            arrived.await;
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
            self.arrived.notify_waiters();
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

// ---------------------------------------------------------------------------------------------
// A database proxy that loses the acknowledgment of one `COMMIT` (spec S8a item 14 (g)).

/// A proxy between a pool and the database. It listens on a loopback TCP port of its own and
/// reaches the database as the test environment does: by a Unix socket, or by host and port when
/// the database URL names a TCP host (as CI's does). While it is armed, the first `COMMIT` it sees
/// is forwarded and applied, and the connection is then dropped before the acknowledgment reaches
/// the client: the requester gets no success body for a write that committed.
pub struct CommitFault {
    pub router: axum::Router,
    armed: Arc<std::sync::atomic::AtomicBool>,
    accept: tokio::task::JoinHandle<()>,
}

/// `url` with its host replaced by the proxy's loopback address. The query string is kept, except
/// the parameters that name a server, which would lead past the proxy.
pub fn through_url(url: &str, port: u16) -> String {
    let (base, query) = url.split_once('?').unwrap_or((url, ""));
    let (scheme, rest) = base.split_once("://").expect("a postgres:// URL");
    let (userinfo, rest) = rest
        .rsplit_once('@')
        .map_or(("", rest), |(user, rest)| (user, rest));
    let database = rest.split_once('/').map_or("", |(_, database)| database);
    let at = if userinfo.is_empty() { "" } else { "@" };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|parameter| {
            let name = parameter
                .split_once('=')
                .map_or(*parameter, |(name, _)| name);
            !matches!(name, "" | "host" | "hostaddr" | "port")
        })
        .collect();
    let query = if kept.is_empty() {
        String::new()
    } else {
        format!("?{}", kept.join("&"))
    };
    format!("{scheme}://{userinfo}{at}127.0.0.1:{port}/{database}{query}")
}

/// Where the proxy connects: the database the test environment uses.
#[derive(Clone)]
enum Upstream {
    Unix(std::path::PathBuf),
    Tcp(String, u16),
}

impl CommitFault {
    /// Starts a proxy to the database of `app` and a router of `app`'s on a pool behind it. The
    /// proxy listens on `127.0.0.1` with a port the system picks, whatever the upstream is, so a
    /// long `TMPDIR` cannot break a socket path either.
    pub async fn start(app: &AuthApp) -> Self {
        Self::targeted(app, "", false, None).await
    }

    /// On a fresh pool, select the transaction by its first preparation of
    /// the given SQL fragment. Disconnect before COMMIT or drop its reply.
    pub async fn targeted(
        app: &AuthApp,
        statement: &'static str,
        disconnect_before_commit: bool,
        gateway: Option<ats_core::ai::LlmGateway>,
    ) -> Self {
        use sqlx::postgres::{PgPoolOptions, PgSslMode};
        let target = app.test_db.connect_options();
        let port = target.get_port();
        let socket_directory = target.get_socket().cloned().or_else(|| {
            let host = target.get_host();
            host.starts_with('/').then(|| host.into())
        });
        let upstream = match socket_directory {
            Some(directory) => Upstream::Unix(directory.join(format!(".s.PGSQL.{port}"))),
            None => Upstream::Tcp(target.get_host().to_owned(), port),
        };
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind the proxy");
        let proxy_port = listener.local_addr().expect("the proxy address").port();
        let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let accept = tokio::spawn({
            let armed = armed.clone();
            async move {
                loop {
                    let Ok((client, _)) = listener.accept().await else {
                        return;
                    };
                    // One failed upstream connect refuses that client only.
                    match &upstream {
                        Upstream::Unix(path) => {
                            if let Ok(stream) = tokio::net::UnixStream::connect(path).await {
                                tokio::spawn(relay(
                                    client,
                                    stream,
                                    armed.clone(),
                                    statement,
                                    disconnect_before_commit,
                                ));
                            }
                        }
                        Upstream::Tcp(host, port) => {
                            if let Ok(stream) =
                                tokio::net::TcpStream::connect((host.as_str(), *port)).await
                            {
                                tokio::spawn(relay(
                                    client,
                                    stream,
                                    armed.clone(),
                                    statement,
                                    disconnect_before_commit,
                                ));
                            }
                        }
                    }
                }
            }
        });
        // The proxy reads the protocol, so the connection through it is not encrypted. The URL
        // keeps the credentials, the database and the query; only the server changes.
        let through: sqlx::postgres::PgConnectOptions = through_url(&app.test_db.url(), proxy_port)
            .parse::<sqlx::postgres::PgConnectOptions>()
            .expect("a URL for the proxy")
            .ssl_mode(PgSslMode::Disable);
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .connect_with(through)
            .await
            .expect("connect through the proxy");
        Self {
            router: super::router_with_gateway(
                &pool,
                app.clock.clone(),
                app.passwords.clone(),
                Vec::new(),
                app.email.clone(),
                app.background.clone(),
                gateway,
            ),
            armed,
            accept,
        }
    }

    /// Loses the acknowledgment of the next `COMMIT`.
    pub fn arm(&self) {
        self.armed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether the fault has been used (it disarms itself).
    pub fn spent(&self) -> bool {
        !self.armed.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for CommitFault {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

async fn relay<C, U>(
    mut client: C,
    mut upstream: U,
    armed: Arc<std::sync::atomic::AtomicBool>,
    statement: &'static str,
    disconnect_before_commit: bool,
) where
    C: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    U: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use std::sync::atomic::Ordering;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // A simple query `COMMIT`: `Q`, the length 11, the text, and its terminator.
    const COMMIT: &[u8] = b"Q\0\0\0\x0bCOMMIT\0";
    let mut selected = statement.is_empty();
    let mut tail = Vec::new();
    let mut from_client = vec![0_u8; 16 * 1024];
    let mut from_server = vec![0_u8; 16 * 1024];
    loop {
        tokio::select! {
            read = client.read(&mut from_client) => {
                let Ok(n) = read else { return };
                if n == 0 { return }
                let chunk = &from_client[..n];
                // Keep enough of the previous read for split SQL and COMMIT frames.
                tail.extend_from_slice(chunk);
                if !selected {
                    selected = tail.windows(statement.len()).any(|w| w == statement.as_bytes());
                }
                let hit = selected && tail.windows(COMMIT.len()).any(|window| window == COMMIT)
                    && armed
                        .compare_exchange(true, false, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok();
                let keep = if selected { COMMIT.len() } else { statement.len() };
                tail.drain(..tail.len().saturating_sub(keep - 1));
                if hit && disconnect_before_commit { return }
                if upstream.write_all(chunk).await.is_err() { return }
                if hit {
                    // The database applies the commit and answers; the answer is dropped with
                    // both connections.
                    let _ = upstream.read(&mut from_server).await;
                    return;
                }
            }
            read = upstream.read(&mut from_server) => {
                let Ok(n) = read else { return };
                if n == 0 { return }
                if client.write_all(&from_server[..n]).await.is_err() { return }
            }
        }
    }
}
