//! A loopback stand-in for Google and Microsoft, OAuth and calendars (spec §7.2).
//!
//! The authorization page approves at once and redirects back. Tests choose who signs in and
//! what goes wrong, in process or through the JSON test side under `/inspector`.

mod calendar;
mod oauth;
mod token;

pub use calendar::{BusyBlock, MockEvent, Recorded};

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Deserialize;
use tokio::sync::oneshot;

/// The client secret the mock accepts. Any non-empty client ID goes with it.
pub const CLIENT_SECRET: &str = "calendar-mock-client-secret";

/// The account that the next authorizations sign in as.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Account {
    pub email: String,
    /// Google's `sub`.
    pub sub: String,
    /// Microsoft's tenant and object IDs.
    pub tid: String,
    pub oid: String,
    /// Microsoft may leave the optional `email` claim out of a work account.
    pub omit_email: bool,
}

impl Account {
    /// An account whose identities all derive from `email`.
    pub fn new(email: &str) -> Self {
        Self {
            email: email.to_owned(),
            sub: format!("sub-{email}"),
            tid: "11111111-1111-1111-1111-111111111111".to_owned(),
            oid: format!("oid-{email}"),
            omit_email: false,
        }
    }
}

impl Default for Account {
    fn default() -> Self {
        Self::new("interviewer@mock.test")
    }
}

/// One thing that goes wrong with the next authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fault {
    Denied,
    /// The calendar scopes are left out of the grant.
    MissingScope,
    NoRefreshToken,
    WrongNonce,
    WrongAudience,
    WrongIssuer,
    BadSignature,
    Expired,
}

/// Holds one code exchange, so that a test can change something while it is in flight.
pub struct Hold {
    reached: oneshot::Receiver<()>,
    release: oneshot::Sender<()>,
}

impl Hold {
    /// Completes when the exchange has arrived.
    pub async fn reached(&mut self) {
        let _ = (&mut self.reached).await;
    }

    /// Lets the exchange answer.
    pub fn release(self) {
        let _ = self.release.send(());
    }
}

pub(crate) type Held = (oneshot::Sender<()>, oneshot::Receiver<()>);

#[derive(Default)]
pub(crate) struct State {
    pub account: Account,
    pub fault: Option<Fault>,
    pub codes: HashMap<String, oauth::PendingCode>,
    /// Live refresh tokens, with the account and scope each was granted for.
    pub refresh_tokens: HashMap<String, oauth::Granted>,
    pub revoked: HashSet<String>,
    pub fail_token: VecDeque<u16>,
    pub fail_revocation: Option<u16>,
    pub revocations: usize,
    pub hold: Option<Held>,
    pub revocation_hold: Option<Held>,
    pub key_number: u32,
    pub key_fetches: u32,
    pub issued: u64,
    /// The time written into ID tokens; `None` for the system clock's.
    pub now: Option<jiff::Timestamp>,
    /// Live access tokens, with the grant each was issued for.
    pub access_tokens: HashMap<String, oauth::Granted>,
    pub calendars: calendar::Calendars,
    pub calendar_hold: Option<Held>,
}

pub(crate) struct Shared {
    pub url: String,
    pub signer: token::Signer,
    state: Mutex<State>,
}

impl Shared {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A running mock; it stops when dropped.
pub struct CalendarMock {
    shared: Arc<Shared>,
    server: tokio::task::JoinHandle<()>,
}

impl CalendarMock {
    pub async fn start() -> io::Result<Self> {
        Self::start_on(0).await
    }

    pub async fn start_on(port: u16) -> io::Result<Self> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
        let shared = Arc::new(Shared {
            url: format!("http://{}", listener.local_addr()?),
            signer: token::Signer::new(),
            state: Mutex::default(),
        });
        let router = oauth::router(Arc::clone(&shared));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(Self { shared, server })
    }

    /// The base URL of every provider host.
    pub fn url(&self) -> &str {
        &self.shared.url
    }

    /// Signs later ID tokens at `now`, for a caller that runs on a manual clock.
    pub fn set_time(&self, now: jiff::Timestamp) {
        self.shared.state().now = Some(now);
    }

    pub fn sign_in_as(&self, account: Account) {
        self.shared.state().account = account;
    }

    pub fn fail_next_authorization(&self, fault: Fault) {
        self.shared.state().fault = Some(fault);
    }

    /// The next token request answers `status`.
    pub fn fail_next_token_request(&self, status: u16) {
        self.shared.state().fail_token.push_back(status);
    }

    /// The next revocation answers `status` and ends nothing.
    pub fn fail_next_revocation(&self, status: u16) {
        self.shared.state().fail_revocation = Some(status);
    }

    /// How many revocation requests arrived, failed ones included.
    pub fn revocations(&self) -> usize {
        self.shared.state().revocations
    }

    /// Ends every grant of the account with this address.
    pub fn revoke(&self, email: &str) {
        oauth::revoke(&mut self.shared.state(), email);
    }

    pub fn hold_next_code_exchange(&self) -> Hold {
        let (reached_tx, reached) = oneshot::channel();
        let (release, release_rx) = oneshot::channel();
        self.shared.state().hold = Some((reached_tx, release_rx));
        Hold { reached, release }
    }

    /// Holds the next revocation before it answers.
    pub fn hold_next_revocation(&self) -> Hold {
        let (reached_tx, reached) = oneshot::channel();
        let (release, release_rx) = oneshot::channel();
        self.shared.state().revocation_hold = Some((reached_tx, release_rx));
        Hold { reached, release }
    }

    /// Signs later tokens under a new key ID.
    pub fn rotate_key_id(&self) {
        self.shared.state().key_number += 1;
    }

    /// Puts busy blocks on the calendar of the account with this address.
    pub fn add_busy(&self, email: &str, busy: impl IntoIterator<Item = BusyBlock>) {
        self.shared
            .state()
            .calendars
            .busy
            .entry(email.to_owned())
            .or_default()
            .extend(busy);
    }

    /// The events of every account, cancelled ones included.
    pub fn events(&self) -> Vec<MockEvent> {
        self.shared.state().calendars.events.clone()
    }

    /// The calendar requests so far, in order.
    pub fn calendar_requests(&self) -> Vec<Recorded> {
        self.shared.state().calendars.requests.clone()
    }

    /// The account's next calendar request answers this instead.
    pub fn answer_next_calendar_request(&self, email: &str, status: u16, body: serde_json::Value) {
        self.shared
            .state()
            .calendars
            .scripted
            .entry(email.to_owned())
            .or_default()
            .push_back(calendar::Scripted { status, body });
    }

    /// Holds the next calendar request until the test releases it.
    pub fn hold_next_calendar_request(&self) -> Hold {
        let (reached_tx, reached) = oneshot::channel();
        let (release, release_rx) = oneshot::channel();
        self.shared.state().calendar_hold = Some((reached_tx, release_rx));
        Hold { reached, release }
    }

    /// New Google events answer with a conference that is still pending.
    pub fn pend_conferences(&self, pending: bool) {
        self.shared.state().calendars.pending_conference = pending;
    }

    pub fn key_fetches(&self) -> u32 {
        self.shared.state().key_fetches
    }
}

impl Drop for CalendarMock {
    fn drop(&mut self) {
        self.server.abort();
    }
}
