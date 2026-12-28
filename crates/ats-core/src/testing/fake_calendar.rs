//! `FakeCalendarProvider`: the deterministic [`CalendarProvider`] of tests (spec §7.2). It makes
//! no network request. It keeps accounts with busy intervals and events in memory, answers by
//! rule, and records every call.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use reqwest::Url;
use tokio::sync::oneshot;

use crate::ai::BoxFuture;
use crate::ids::ScheduledEventId;
use crate::scheduling::calendar::{
    AuthorizationRequest, CalendarError, CalendarProvider, CodeExchange, Credential, Grant,
    Interval, NewEvent, ProviderEvent, ProviderEventId, ProviderKind, ReconnectReason,
};
use crate::secret::Secret;

/// A call of the provider, by method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    ExchangeCode,
    FreeBusy,
    CreateEvent,
    FindEvent,
    DeleteEvent,
    PurgeEvent,
    Revoke,
}

/// One recorded call. `account` is `None` when the code or token named no account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedCall {
    pub method: Method,
    pub account: Option<String>,
}

/// How a test connects an account.
#[derive(Debug, Clone)]
pub struct FakeAccount {
    /// What [`CalendarProvider::exchange_code`] accepts.
    pub code: String,
    /// The refresh token the exchange grants, until a rotation.
    pub refresh_token: String,
}

/// A held call. It has not answered, and has changed nothing, until [`release`](Self::release).
#[must_use = "a dropped hold releases the call"]
pub struct Hold {
    reached: oneshot::Receiver<()>,
    release: oneshot::Sender<()>,
}

impl Hold {
    /// Waits until the call arrives.
    pub async fn reached(&mut self) {
        (&mut self.reached)
            .await
            .expect("the fake provider is alive");
    }

    /// Lets the call answer.
    pub fn release(self) {
        // The caller may have dropped the call at its deadline.
        let _ = self.release.send(());
    }
}

struct Gate {
    method: Method,
    reached: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
}

#[derive(Default)]
struct Account {
    email: Option<String>,
    refresh_token: String,
    refused: bool,
    granted_scopes: Vec<String>,
    busy: Vec<Interval>,
    events: BTreeMap<ScheduledEventId, NewEvent>,
}

#[derive(Default)]
struct State {
    accounts: BTreeMap<String, Account>,
    calls: Vec<RecordedCall>,
    failures: VecDeque<CalendarError>,
    gates: Vec<Gate>,
    lost_answers: Vec<Method>,
    rotate: bool,
    withhold_join_url: bool,
    next_token: u64,
}

impl State {
    fn account_of_token(&self, token: &str) -> Option<String> {
        self.accounts
            .iter()
            .find(|(_, account)| account.refresh_token == token)
            .map(|(id, _)| id.clone())
    }
}

/// The deterministic provider. Cloning shares the accounts and the recording.
#[derive(Clone)]
pub struct FakeCalendarProvider {
    state: Arc<Mutex<State>>,
    kind: ProviderKind,
}

impl Default for FakeCalendarProvider {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            kind: ProviderKind::Google,
        }
    }
}

impl FakeCalendarProvider {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stands in for `kind` instead of Google.
    pub fn with_kind(mut self, kind: ProviderKind) -> Self {
        self.kind = kind;
        self
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("the fake provider's state")
    }

    /// Adds an account with an empty calendar.
    pub fn add_account(&self, provider_account_id: &str, email: Option<&str>) -> FakeAccount {
        let refresh_token = format!("fake-refresh-{provider_account_id}");
        self.state().accounts.insert(
            provider_account_id.to_owned(),
            Account {
                email: email.map(str::to_owned),
                refresh_token: refresh_token.clone(),
                granted_scopes: vec!["calendar".to_owned()],
                ..Account::default()
            },
        );
        FakeAccount {
            code: format!("fake-code-{provider_account_id}"),
            refresh_token,
        }
    }

    /// Replaces the account's busy intervals.
    pub fn set_busy(&self, provider_account_id: &str, busy: Vec<Interval>) {
        self.with_account(provider_account_id, |account| account.busy = busy);
    }

    /// Sets the scopes that a later exchange reports as granted.
    pub fn set_granted_scopes(&self, provider_account_id: &str, scopes: &[&str]) {
        self.with_account(provider_account_id, |account| {
            account.granted_scopes = scopes.iter().map(|&scope| scope.to_owned()).collect();
        });
    }

    /// Every later call with the account's token answers `token_revoked`, until the next
    /// exchange grants a new one.
    pub fn refuse_refresh_token(&self, provider_account_id: &str) {
        self.with_account(provider_account_id, |account| account.refused = true);
    }

    fn with_account(&self, id: &str, change: impl FnOnce(&mut Account)) {
        change(
            self.state()
                .accounts
                .get_mut(id)
                .expect("an account the test added"),
        );
    }

    /// Makes the next `count` calls fail with `error`. A time out is
    /// [`CalendarError::Retryable`].
    pub fn fail_next(&self, count: usize, error: CalendarError) {
        self.state()
            .failures
            .extend(std::iter::repeat_n(error, count));
    }

    /// The next call of `method` takes effect, and its answer is lost: the caller gets
    /// [`CalendarError::Retryable`], as after a time out.
    pub fn lose_next_answer(&self, method: Method) {
        self.state().lost_answers.push(method);
    }

    /// Holds the next call of `method`.
    pub fn hold_next(&self, method: Method) -> Hold {
        let (reached_sender, reached) = oneshot::channel();
        let (release, release_receiver) = oneshot::channel();
        self.state().gates.push(Gate {
            method,
            reached: reached_sender,
            release: release_receiver,
        });
        Hold { reached, release }
    }

    /// Makes every later call with a credential rotate its refresh token.
    pub fn rotate_refresh_tokens(&self) {
        self.state().rotate = true;
    }

    /// While `true`, events come without a join link, as a pending conference does.
    pub fn withhold_join_url(&self, withhold: bool) {
        self.state().withhold_join_url = withhold;
    }

    /// Every call, in order of arrival.
    pub fn calls(&self) -> Vec<RecordedCall> {
        self.state().calls.clone()
    }

    /// The events of the account's calendar.
    pub fn events(&self, provider_account_id: &str) -> Vec<NewEvent> {
        self.state()
            .accounts
            .get(provider_account_id)
            .map(|account| account.events.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Records the call, waits for its hold, and applies the failure rules.
    async fn arrive(&self, method: Method, account: Option<String>) -> Result<(), CalendarError> {
        let gate = {
            let mut state = self.state();
            state.calls.push(RecordedCall { method, account });
            let held = state.gates.iter().position(|gate| gate.method == method);
            held.map(|index| state.gates.remove(index))
        };
        if let Some(gate) = gate {
            // A dropped `Hold` releases the call.
            let _ = gate.reached.send(());
            let _ = gate.release.await;
        }
        self.state().failures.pop_front().map_or(Ok(()), Err)
    }

    /// Runs `answer` on the account of the credential's token.
    async fn call<T>(
        &self,
        method: Method,
        credential: &Credential,
        answer: impl FnOnce(&mut Account, bool) -> T,
    ) -> Result<T, CalendarError> {
        const REVOKED: CalendarError = CalendarError::NeedsReconnect {
            reason: ReconnectReason::TokenRevoked,
        };
        let token = credential.refresh_token.expose();
        let id = self.state().account_of_token(token);
        self.arrive(method, id).await?;
        let mut state = self.state();
        let id = state.account_of_token(token).ok_or(REVOKED)?;
        let State {
            accounts,
            rotate,
            next_token,
            withhold_join_url,
            ..
        } = &mut *state;
        let account = accounts.get_mut(&id).ok_or(REVOKED)?;
        if account.refused {
            return Err(REVOKED);
        }
        if *rotate {
            *next_token += 1;
            account.refresh_token = format!("fake-refresh-{id}-{next_token}");
            credential.rotate(Secret::new(account.refresh_token.clone()));
        }
        let answer = answer(account, *withhold_join_url);
        if let Some(lost) = state.lost_answers.iter().position(|lost| *lost == method) {
            state.lost_answers.remove(lost);
            return Err(CalendarError::Retryable);
        }
        Ok(answer)
    }
}

fn provider_event(id: ScheduledEventId, withhold_join_url: bool) -> ProviderEvent {
    let hex = id.as_uuid().simple();
    ProviderEvent {
        id: ProviderEventId(hex.to_string()),
        join_url: (!withhold_join_url).then(|| format!("https://meet.example.test/{hex}")),
    }
}

fn remove(account: &mut Account, event: &ProviderEventId) {
    account
        .events
        .retain(|id, _| id.as_uuid().simple().to_string() != event.0);
}

impl CalendarProvider for FakeCalendarProvider {
    fn kind(&self) -> ProviderKind {
        self.kind
    }

    fn authorization_url(&self, request: &AuthorizationRequest) -> Url {
        let mut url = Url::parse("https://calendar.example.test/authorize").expect("a fixed URL");
        url.query_pairs_mut()
            .append_pair("state", request.state.expose())
            .append_pair("nonce", request.nonce.expose())
            .append_pair("code_challenge", &request.code_challenge)
            .append_pair("redirect_uri", &request.redirect_uri);
        url
    }

    fn exchange_code<'a>(
        &'a self,
        exchange: &'a CodeExchange,
    ) -> BoxFuture<'a, Result<Grant, CalendarError>> {
        Box::pin(async move {
            let id = exchange
                .code
                .expose()
                .strip_prefix("fake-code-")
                .map(str::to_owned)
                .filter(|id| self.state().accounts.contains_key(id));
            self.arrive(Method::ExchangeCode, id.clone()).await?;
            let refused = CalendarError::Permanent {
                code: "exchange_failed",
            };
            let id = id.ok_or(refused)?;
            let mut state = self.state();
            let State {
                accounts,
                next_token,
                ..
            } = &mut *state;
            let account = accounts.get_mut(&id).ok_or(refused)?;
            if account.refused {
                *next_token += 1;
                account.refresh_token = format!("fake-refresh-{id}-{next_token}");
                account.refused = false;
            }
            Ok(Grant {
                refresh_token: Secret::new(account.refresh_token.clone()),
                granted_scopes: account.granted_scopes.clone(),
                account_email: account.email.clone(),
                provider_account_id: id.clone(),
            })
        })
    }

    fn free_busy<'a>(
        &'a self,
        credential: &'a Credential,
        window: Interval,
    ) -> BoxFuture<'a, Result<Vec<Interval>, CalendarError>> {
        Box::pin(self.call(Method::FreeBusy, credential, move |account, _| {
            account
                .busy
                .iter()
                .copied()
                .filter(|busy| busy.overlaps(&window))
                .collect()
        }))
    }

    fn create_event<'a>(
        &'a self,
        credential: &'a Credential,
        event: &'a NewEvent,
    ) -> BoxFuture<'a, Result<ProviderEvent, CalendarError>> {
        Box::pin(
            self.call(Method::CreateEvent, credential, move |account, withhold| {
                account
                    .events
                    .entry(event.scheduled_event_id)
                    .or_insert_with(|| event.clone());
                provider_event(event.scheduled_event_id, withhold)
            }),
        )
    }

    fn find_event<'a>(
        &'a self,
        credential: &'a Credential,
        scheduled_event_id: ScheduledEventId,
    ) -> BoxFuture<'a, Result<Option<ProviderEvent>, CalendarError>> {
        Box::pin(
            self.call(Method::FindEvent, credential, move |account, withhold| {
                account
                    .events
                    .contains_key(&scheduled_event_id)
                    .then(|| provider_event(scheduled_event_id, withhold))
            }),
        )
    }

    fn delete_event<'a>(
        &'a self,
        credential: &'a Credential,
        event: &'a ProviderEventId,
    ) -> BoxFuture<'a, Result<(), CalendarError>> {
        Box::pin(
            self.call(Method::DeleteEvent, credential, move |account, _| {
                remove(account, event);
            }),
        )
    }

    fn purge_event<'a>(
        &'a self,
        credential: &'a Credential,
        event: &'a ProviderEventId,
    ) -> BoxFuture<'a, Result<(), CalendarError>> {
        Box::pin(
            self.call(Method::PurgeEvent, credential, move |account, _| {
                remove(account, event);
            }),
        )
    }

    fn revoke<'a>(
        &'a self,
        credential: &'a Credential,
    ) -> BoxFuture<'a, Result<(), CalendarError>> {
        Box::pin(self.call(Method::Revoke, credential, |account, _| {
            account.refused = true;
        }))
    }
}
