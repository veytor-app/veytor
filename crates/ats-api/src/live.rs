//! The live pipeline hub, its poller, and the streams of a board (spec §7.10,
//! ADR 0009).
//!
//! One hub per API instance. The poller reads the committed outbox below the
//! horizon and hands each batch to the hub; the hub queues the frames to the
//! subscribers of each job, under one lock, and then advances its delivered
//! position. A stream's frames always leave in queue order, so a keep-alive can
//! never carry a position past a frame the client has not received.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ats_core::ai::clock::Clock;
use ats_core::ids::{JobId, OrganizationId, SessionId, UserId};
use ats_core::pipeline::events::{self, CursorKeys, EventKind, LiveSettings, Poll, Position};
use sqlx::PgPool;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::StreamGuard;
use crate::error::ApiError;

/// The most frames one subscriber's queue holds before it is dropped for a
/// resync.
const QUEUE_FRAMES: usize = 256;
/// The most bytes one subscriber's queue holds.
const QUEUE_BYTES: usize = 256 * 1024;
/// The most application IDs a coalesced frame names.
const COALESCE_APPLICATIONS: usize = 100;
/// A send that does not finish in this time closes the stream.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// A poll statement that runs longer is abandoned and the poller restarts.
const POLL_TIMEOUT: Duration = Duration::from_secs(5);

/// One server-sent-event frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// The sealed position; only the last frame of a batch carries one.
    pub id: Option<String>,
    /// `None` for a keep-alive.
    pub event: Option<String>,
    /// The JSON data of an event.
    pub data: Option<String>,
}

impl Frame {
    pub fn control(event: &str) -> Self {
        Self {
            id: None,
            event: Some(event.to_owned()),
            data: Some("{}".to_owned()),
        }
    }

    pub fn resync() -> Self {
        Self::control("resync")
    }

    pub fn ended() -> Self {
        Self::control("ended")
    }

    pub fn reconnect() -> Self {
        Self::control("reconnect")
    }

    pub fn delayed() -> Self {
        Self::control("delayed")
    }

    pub fn live() -> Self {
        Self::control("live")
    }

    fn keep_alive(id: String) -> Self {
        Self {
            id: Some(id),
            event: None,
            data: None,
        }
    }

    /// The size this frame takes in a subscriber's queue.
    fn size(&self) -> usize {
        self.id.as_ref().map_or(0, String::len)
            + self.event.as_ref().map_or(0, String::len)
            + self.data.as_ref().map_or(0, String::len)
    }
}

/// Why a connect was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooManyStreams;

struct EventBatch {
    key: (Uuid, Uuid, EventKind),
    stages: Vec<Uuid>,
    applications: Vec<Uuid>,
}

struct Subscriber {
    organization: Uuid,
    job: Uuid,
    session: Uuid,
    user: Uuid,
    queue: VecDeque<Arc<Frame>>,
    bytes: usize,
    closed: bool,
}

#[derive(Default)]
struct Counts {
    sessions: HashMap<Uuid, usize>,
    users: HashMap<Uuid, usize>,
    organizations: HashMap<Uuid, usize>,
}

impl Counts {
    fn add(&mut self, session: Uuid, user: Uuid, organization: Uuid) {
        *self.sessions.entry(session).or_default() += 1;
        *self.users.entry(user).or_default() += 1;
        *self.organizations.entry(organization).or_default() += 1;
    }

    fn remove(&mut self, session: Uuid, user: Uuid, organization: Uuid) {
        for (map, key) in [
            (&mut self.sessions, session),
            (&mut self.users, user),
            (&mut self.organizations, organization),
        ] {
            if let Some(count) = map.get_mut(&key) {
                *count -= 1;
                if *count == 0 {
                    map.remove(&key);
                }
            }
        }
    }
}

fn count(map: &HashMap<Uuid, usize>, key: Uuid) -> usize {
    map.get(&key).copied().unwrap_or_default()
}

struct State {
    delivered: Position,
    /// Whether `delivered` was read from the horizon yet.
    started: bool,
    subscribers: BTreeMap<u64, Subscriber>,
    by_key: HashMap<(Uuid, Uuid), Vec<u64>>,
    counts: Counts,
    next_id: u64,
    delayed: bool,
    draining: bool,
    last_poll_ok: Option<Instant>,
}

/// The live board of one API instance.
pub struct LiveHub {
    pub settings: LiveSettings,
    keys: Arc<CursorKeys>,
    clock: Arc<dyn Clock>,
    /// The poller's own connection pool of one, so streams and refetches cannot
    /// starve it (ADR 0009 §2).
    poll_pool: PgPool,
    state: Mutex<State>,
    /// Incremented after every fan-out; a stream waits for the next value.
    changed: watch::Sender<u64>,
    /// Wakes the poller when this instance wrote an event.
    poll_wake: tokio::sync::Notify,
    guard_checks: Option<watch::Sender<()>>,
    shutdown: watch::Sender<bool>,
}

/// A registered stream: its ID and the delivered position at registration.
pub struct Subscription {
    pub id: u64,
    pub delivered: Position,
}

impl LiveHub {
    /// The keys that seal every cursor of this API.
    pub(crate) fn cursor_keys(&self) -> &CursorKeys {
        &self.keys
    }

    pub fn new(
        settings: LiveSettings,
        keys: Arc<CursorKeys>,
        clock: Arc<dyn Clock>,
        poll_pool: PgPool,
    ) -> Arc<Self> {
        let (shutdown, _) = watch::channel(false);
        let (changed, _) = watch::channel(0);
        Arc::new(Self {
            settings,
            keys,
            clock,
            poll_pool,
            state: Mutex::new(State {
                delivered: Position { tx_id: 0, id: 0 },
                started: false,
                subscribers: BTreeMap::new(),
                by_key: HashMap::new(),
                counts: Counts::default(),
                next_id: 1,
                delayed: false,
                draining: false,
                last_poll_ok: None,
            }),
            changed,
            poll_wake: tokio::sync::Notify::new(),
            guard_checks: None,
            shutdown,
        })
    }

    /// A hub for tests: the poller shares the API's pool, the real clock.
    pub fn for_tests(
        settings: LiveSettings,
        keys: Arc<CursorKeys>,
        clock: Arc<dyn Clock>,
        pool: PgPool,
    ) -> Arc<Self> {
        let mut hub = Self::new(settings, keys, clock, pool);
        Arc::get_mut(&mut hub).unwrap().guard_checks = Some(watch::channel(()).0);
        hub
    }

    /// Synchronize a test with a completed lease renewal, never the initial subscription.
    pub fn guard_checks(&self) -> watch::Receiver<()> {
        self.guard_checks.as_ref().expect("test hub").subscribe()
    }

    pub fn keys(&self) -> &CursorKeys {
        &self.keys
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    pub fn seal(&self, organization: OrganizationId, job: JobId, position: Position) -> String {
        self.keys.seal(organization, job, position)
    }

    pub fn open(&self, organization: OrganizationId, job: JobId, cursor: &str) -> Option<Position> {
        self.keys.open(organization, job, cursor)
    }

    fn seal_ids(&self, organization: Uuid, job: Uuid, position: Position) -> String {
        self.seal(
            OrganizationId::from_uuid(organization),
            JobId::from_uuid(job),
            position,
        )
    }

    /// A handle that reports the server shutdown.
    pub fn shutdown_handle(&self) -> watch::Receiver<bool> {
        self.shutdown.subscribe()
    }

    /// Ends every stream with `reconnect` (a server shutdown, ADR 0009 §6).
    pub fn shutdown(&self) {
        {
            let mut state = self.state.lock().expect("hub lock");
            for subscriber in state.subscribers.values_mut() {
                subscriber.queue.clear();
                subscriber.bytes = 0;
                let frame = Arc::new(Frame::reconnect());
                subscriber.bytes = frame.size();
                subscriber.queue.push_back(frame);
                subscriber.closed = true;
            }
            state.by_key.clear();
            state.counts = Counts::default();
        }
        // Kept even when nobody listens yet: a later subscriber must see it.
        self.shutdown.send_replace(true);
        self.notify();
    }

    fn notify(&self) {
        self.changed.send_modify(|version| *version += 1);
    }

    /// Wakes the poller after this instance wrote an event.
    pub fn notify_poll(&self) {
        self.poll_wake.notify_one();
    }

    /// Registers a stream for one board, or refuses it over a limit. The caller
    /// has already authorized the request.
    pub fn subscribe(
        &self,
        organization: OrganizationId,
        job: JobId,
        session: SessionId,
        user: UserId,
    ) -> Result<Subscription, TooManyStreams> {
        let mut state = self.state.lock().expect("hub lock");
        let (session, user, organization) =
            (session.as_uuid(), user.as_uuid(), organization.as_uuid());
        let over = count(&state.counts.sessions, session) >= self.settings.max_per_session
            || count(&state.counts.users, user) >= self.settings.max_per_user
            || count(&state.counts.organizations, organization)
                >= self.settings.max_per_organization
            || state.subscribers.len() >= self.settings.max_per_instance;
        if over {
            return Err(TooManyStreams);
        }
        let id = state.next_id;
        state.next_id += 1;
        let delivered = state.delivered;
        state
            .by_key
            .entry((organization, job.as_uuid()))
            .or_default()
            .push(id);
        state.counts.add(session, user, organization);
        let mut queue = VecDeque::new();
        if state.delayed {
            queue.push_back(Arc::new(Frame::delayed()));
        }
        state.subscribers.insert(
            id,
            Subscriber {
                organization,
                job: job.as_uuid(),
                session,
                user,
                bytes: queue.iter().map(|frame| frame.size()).sum(),
                queue,
                closed: false,
            },
        );
        Ok(Subscription { id, delivered })
    }

    /// Removes a stream. Called once by its task when it ends.
    pub fn unsubscribe(&self, id: u64) {
        let mut state = self.state.lock().expect("hub lock");
        if let Some(subscriber) = state.subscribers.remove(&id) {
            let key = (subscriber.organization, subscriber.job);
            if let Some(ids) = state.by_key.get_mut(&key) {
                ids.retain(|other| *other != id);
                if ids.is_empty() {
                    state.by_key.remove(&key);
                }
            }
            state
                .counts
                .remove(subscriber.session, subscriber.user, subscriber.organization);
        }
    }

    /// The number of open streams, for the gauge.
    pub fn open_streams(&self) -> usize {
        self.state.lock().expect("hub lock").subscribers.len()
    }

    /// The hub's delivered position.
    pub fn delivered(&self) -> Position {
        self.state.lock().expect("hub lock").delivered
    }

    /// Whether the server asked the streams to end.
    pub fn shutdown_requested(&self) -> bool {
        *self.shutdown.borrow()
    }

    /// Queues frames to every subscriber of the jobs they name, then advances
    /// the delivered position, under one lock (ADR 0009 §5).
    pub fn record_poll(&self, poll: Poll) {
        let mut state = self.state.lock().expect("hub lock");
        state.last_poll_ok = Some(Instant::now());
        if !state.started {
            state.delivered = Position::at_horizon(poll.horizon);
            state.started = true;
            if state.subscribers.is_empty() {
                return;
            }
        }
        // A poller whose position is below the sweep frontier was stalled
        // (suspended instance, long backlog): it restarts at the horizon and
        // every subscriber resyncs.
        if state.delivered.tx_id < poll.frontier {
            state.delivered = Position::at_horizon(poll.horizon);
            for subscriber in state.subscribers.values_mut() {
                push(subscriber, Arc::new(Frame::resync()));
            }
            drop(state);
            self.notify();
            return;
        }
        state.draining = poll.events.len() >= events::POLL_LIMIT;
        let delivered = if state.draining {
            poll.events.last().map(|event| event.position)
        } else {
            Some(Position::at_horizon(poll.horizon))
        }
        .unwrap_or(state.delivered);

        // Coalesce one batch per (job, kind), in first-seen order.
        let mut groups = Vec::new();
        let mut index: HashMap<(Uuid, Uuid, EventKind), usize> = HashMap::new();
        for event in &poll.events {
            let key = (
                event.organization_id.as_uuid(),
                event.job_id.as_uuid(),
                event.kind,
            );
            let entry = *index.entry(key).or_insert_with(|| {
                groups.push(EventBatch {
                    key,
                    stages: Vec::new(),
                    applications: Vec::new(),
                });
                groups.len() - 1
            });
            let group = &mut groups[entry];
            if group.applications.len() > COALESCE_APPLICATIONS {
                continue;
            }
            for stage in &event.stage_ids {
                if !group.stages.contains(stage) {
                    group.stages.push(*stage);
                }
            }
            for application in &event.application_ids {
                if !group.applications.contains(application) {
                    group.applications.push(*application);
                }
            }
        }
        let mut frames: Vec<((Uuid, Uuid), Vec<Frame>)> = Vec::new();
        let mut frames_index: HashMap<(Uuid, Uuid), usize> = HashMap::new();
        for EventBatch {
            key: (organization, job, kind),
            stages: stage_ids,
            applications: application_ids,
        } in groups
        {
            let frame = if application_ids.len() > COALESCE_APPLICATIONS {
                Frame::resync()
            } else {
                Frame {
                    id: None,
                    event: Some(kind.as_str().to_owned()),
                    data: Some(
                        serde_json::json!({
                            "job_id": job,
                            "stage_ids": stage_ids,
                            "application_ids": application_ids,
                        })
                        .to_string(),
                    ),
                }
            };
            let entry = *frames_index.entry((organization, job)).or_insert_with(|| {
                frames.push(((organization, job), Vec::new()));
                frames.len() - 1
            });
            frames[entry].1.push(frame);
        }
        for ((organization, job), frames) in frames {
            let Some(ids) = state.by_key.get(&(organization, job)).cloned() else {
                continue;
            };
            let mut frames = frames;
            if let Some(last) = frames.last_mut() {
                last.id = Some(self.seal_ids(organization, job, delivered));
            }
            let shared: Vec<_> = frames.into_iter().map(Arc::new).collect();
            for id in ids {
                if let Some(subscriber) = state.subscribers.get_mut(&id) {
                    for frame in &shared {
                        push(subscriber, Arc::clone(frame));
                    }
                }
            }
        }
        state.delivered = delivered;
        drop(state);
        self.notify();
    }

    /// Re-evaluates the delayed state: `delayed` while polling stopped or the
    /// oldest readable row is old, `live` once neither holds.
    pub fn evaluate_delay(&self, oldest_pending_secs: Option<f64>, poll_succeeded: bool) {
        let mut state = self.state.lock().expect("hub lock");
        if poll_succeeded {
            tracing::debug!(target: "pipeline_live", horizon_lag_seconds = oldest_pending_secs.unwrap_or_default().max(0.0), open_streams = state.subscribers.len(), "pipeline gauges");
            state.last_poll_ok = Some(Instant::now());
        }
        let stalled = state
            .last_poll_ok
            .is_none_or(|at| at.elapsed() >= self.settings.delayed_threshold);
        let backlog = oldest_pending_secs
            .is_some_and(|secs| secs >= self.settings.delayed_threshold.as_secs_f64());
        // The watchdog cannot clear a backlog observed by the last successful poll.
        let delayed = stalled || backlog || ((!poll_succeeded || state.draining) && state.delayed);
        if delayed == state.delayed {
            return;
        }
        state.delayed = delayed;
        let frame = Arc::new(if delayed {
            Frame::delayed()
        } else {
            Frame::live()
        });
        for subscriber in state.subscribers.values_mut() {
            push(subscriber, frame.clone());
        }
        drop(state);
        self.notify();
    }

    /// The keep-alive of a stream: the position of the last frame queued to it,
    /// read under the hub's lock, only while its queue is empty.
    pub fn keep_alive(&self, id: u64) -> Option<Frame> {
        let state = self.state.lock().expect("hub lock");
        let subscriber = state.subscribers.get(&id)?;
        if subscriber.closed || !subscriber.queue.is_empty() {
            return None;
        }
        Some(Frame::keep_alive(self.seal_ids(
            subscriber.organization,
            subscriber.job,
            state.delivered,
        )))
    }

    /// The next queued frame of a stream, waiting until one arrives. `None` when
    /// the stream is closed.
    pub async fn next_frame(&self, id: u64) -> Option<Arc<Frame>> {
        let mut changed = self.changed.subscribe();
        loop {
            {
                let mut state = self.state.lock().expect("hub lock");
                let subscriber = state.subscribers.get_mut(&id)?;
                if let Some(frame) = subscriber.queue.pop_front() {
                    subscriber.bytes = subscriber.bytes.saturating_sub(frame.size());
                    return Some(frame);
                }
                if subscriber.closed {
                    return None;
                }
            }
            if changed.changed().await.is_err() {
                return None;
            }
        }
    }

    /// Polls once and records the result.
    pub async fn poll_once(&self) -> Result<Poll, ats_core::db::DbError> {
        let poll = events::poll_after(&self.poll_pool, self.delivered()).await?;
        self.record_poll(poll.clone());
        self.evaluate_delay(poll.oldest_pending_secs, true);
        Ok(poll)
    }

    /// Drops the positions of another PostgreSQL server, then starts the poller. A failed reset
    /// only warns: every sweep tries it again.
    pub async fn start(self: &Arc<Self>) {
        if let Err(error) = events::reset_foreign_positions(&self.poll_pool).await {
            tracing::warn!(%error, "could not check the stored live board positions");
        }
        self.spawn();
    }

    /// The poller of this instance and its watchdog, until shutdown.
    pub fn spawn(self: &Arc<Self>) {
        let hub = Arc::clone(self);
        let mut shutdown = self.shutdown.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown.changed() => return,
                    _ = tokio::time::sleep(hub.settings.poll_interval) => {}
                    _ = hub.poll_wake.notified() => {}
                }
                // Isolate each poll so a failed task cannot take the supervisor
                // or its delivered position with it.
                let worker = Arc::clone(&hub);
                let task = tokio::spawn(async move {
                    tokio::time::timeout(POLL_TIMEOUT, worker.poll_once()).await
                });
                if !matches!(task.await, Ok(Ok(Ok(_)))) {
                    hub.evaluate_delay(None, false);
                }
            }
        });
        let hub = Arc::clone(self);
        let mut shutdown = self.shutdown.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown.changed() => return,
                    _ = tokio::time::sleep(hub.settings.poll_interval) => {}
                }
                hub.evaluate_delay(None, false);
            }
        });
    }
}

fn push(subscriber: &mut Subscriber, frame: Arc<Frame>) {
    if subscriber.closed {
        return;
    }
    let size = frame.size();
    if subscriber.queue.len() >= QUEUE_FRAMES || subscriber.bytes + size > QUEUE_BYTES {
        subscriber.queue.clear();
        subscriber.bytes = 0;
        let resync = Arc::new(Frame::resync());
        subscriber.bytes = resync.size();
        subscriber.queue.push_back(resync);
        return;
    }
    subscriber.bytes += size;
    subscriber.queue.push_back(frame);
}

/// Starts a stream: registers it, replays what it missed, then forwards live
/// frames until it ends. The returned receiver is the SSE body.
#[allow(clippy::too_many_arguments)]
pub async fn open_stream(
    state: &AppState,
    hub: &Arc<LiveHub>,
    guard: StreamGuard,
    organization: OrganizationId,
    job: JobId,
    session: SessionId,
    user: UserId,
    after: Option<Position>,
) -> Result<FrameStream, ApiError> {
    let subscription =
        hub.subscribe(organization, job, session, user)
            .map_err(|TooManyStreams| ApiError::TooManyStreams {
                retry_after: hub.settings.retry_after,
            })?;
    let Subscription { id, delivered } = subscription;
    let (sender, receiver) = mpsc::channel(16);
    let (finish, terminal) = tokio::sync::oneshot::channel();
    let hub = Arc::clone(hub);
    let pool = state.pool.clone();
    let settings = hub.settings.clone();
    let mut shutdown = hub.shutdown_handle();
    let window = settings.check_interval;
    let deadline = Arc::new(Mutex::new(tokio::time::Instant::now() + window));
    let lease = deadline.clone();
    state.background.spawn(async move {
        // Pause the entire delivery future (including replay and blocked sends)
        // while checking access. Shutdown and lifetime also bound the check.
        let deliver = async {
            let mut first = Vec::new();
            match after {
                None => first.push(Arc::new(Frame::resync())),
                Some(after) => {
                    match events::replay(
                        &pool,
                        organization,
                        job,
                        after,
                        delivered,
                        events::POLL_LIMIT + 1,
                    )
                    .await
                    {
                        Ok(replay)
                            if after.tx_id < replay.frontier
                                || replay.foreign_position
                                || replay.events.len() > events::POLL_LIMIT =>
                        {
                            first.push(Arc::new(Frame::resync()));
                        }
                        Ok(replay) => {
                            for event in replay.events {
                                first.push(Arc::new(event_frame(&hub, organization, job, &event)));
                            }
                        }
                        Err(_) => first.push(Arc::new(Frame::resync())),
                    }
                }
            }
            let send = |frame| tokio::time::timeout(SEND_TIMEOUT, sender.send(frame));
            for frame in first {
                if !matches!(send(frame).await, Ok(Ok(()))) {
                    return;
                }
            }
            let mut keep_alive = tokio::time::interval(settings.keep_alive);
            keep_alive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // The first tick is immediate: a quiet stream sends its first byte
            // after the replay, which some browsers wait for to report it open.
            loop {
                let frame = tokio::select! {
                    _ = keep_alive.tick() => {
                        let Some(frame) = hub.keep_alive(id) else { continue };
                        Arc::new(frame)
                    }
                    frame = hub.next_frame(id) => {
                        let Some(frame) = frame else { return };
                        frame
                    }
                };
                if !matches!(send(frame).await, Ok(Ok(()))) {
                    return;
                }
            }
        };
        let authorized_delivery = async {
            tokio::pin!(deliver);
            loop {
                let expires = *lease.lock().expect("stream deadline");
                tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(expires - window / 2) => {
                        let started = tokio::time::Instant::now();
                        let allowed = tokio::time::timeout_at(expires, guard.still_authorized()).await;
                        let mut until = lease.lock().expect("stream deadline");
                        if !matches!(allowed, Ok(true)) || tokio::time::Instant::now() >= expires {
                            return Some(Frame::ended());
                        }
                        *until = started + window;
                        if let Some(checks) = &hub.guard_checks {
                            checks.send_replace(());
                        }
                    }
                    _ = &mut deliver => return None,
                }
            }
        };
        let last = tokio::select! {
            biased;
            _ = sender.closed() => None,
            _ = shutdown.wait_for(|stopped| *stopped) => Some(Frame::reconnect()),
            _ = tokio::time::sleep(settings.stream_lifetime) => None,
            last = authorized_delivery => last,
        };
        let _ = finish.send(last);
        hub.unsubscribe(id);
    });
    Ok(FrameStream {
        deadline,
        receiver,
        terminal: Some(terminal),
    })
}

fn event_frame(
    hub: &LiveHub,
    organization: OrganizationId,
    job: JobId,
    event: &events::PolledEvent,
) -> Frame {
    Frame {
        id: Some(hub.seal(organization, job, event.position)),
        event: Some(event.kind.as_str().to_owned()),
        data: Some(
            serde_json::json!({
                "job_id": event.job_id.as_uuid(),
                "stage_ids": event.stage_ids,
                "application_ids": event.application_ids,
            })
            .to_string(),
        ),
    }
}

/// The SSE body of one stream: the frames its task sends, in order.
pub struct FrameStream {
    deadline: Arc<Mutex<tokio::time::Instant>>,
    receiver: mpsc::Receiver<Arc<Frame>>,
    terminal: Option<tokio::sync::oneshot::Receiver<Option<Frame>>>,
}

fn sse_event(frame: &Frame) -> axum::response::sse::Event {
    let mut event = axum::response::sse::Event::default();
    if let Some(id) = &frame.id {
        event = event.id(id);
    }
    if let Some(name) = &frame.event {
        event = event.event(name);
    }
    if let Some(data) = &frame.data {
        event = event.data(data);
    }
    event
}

impl futures_util::Stream for FrameStream {
    type Item = Result<axum::response::sse::Event, std::convert::Infallible>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::task::Poll;
        let Some(terminal) = &mut self.terminal else {
            return Poll::Ready(None);
        };
        if let Poll::Ready(result) = std::pin::Pin::new(terminal).poll(cx) {
            self.terminal = None;
            self.receiver.close();
            return Poll::Ready(result.ok().flatten().map(|frame| Ok(sse_event(&frame))));
        }
        // The producer can be waiting for a connection while this body still
        // has frames queued. Never drain them past the last successful check.
        if tokio::time::Instant::now() >= *self.deadline.lock().expect("stream deadline") {
            self.terminal = None;
            self.receiver.close();
            return Poll::Ready(Some(Ok(sse_event(&Frame::ended()))));
        }
        match self.receiver.poll_recv(cx) {
            std::task::Poll::Ready(Some(frame)) => {
                std::task::Poll::Ready(Some(Ok(sse_event(&frame))))
            }
            std::task::Poll::Ready(None) => std::task::Poll::Ready(None),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ats_core::ai::clock::SystemClock;
    use ats_core::pipeline::events::PolledEvent;

    fn hub() -> Arc<LiveHub> {
        LiveHub::for_tests(
            LiveSettings::default(),
            Arc::new(CursorKeys::for_tests(7)),
            Arc::new(SystemClock),
            sqlx::postgres::PgPoolOptions::new().connect_lazy_with(Default::default()),
        )
    }

    #[tokio::test]
    async fn limits_count_sessions_users_and_organizations_independently() {
        let hub = hub();
        let org = OrganizationId::new();
        let job = JobId::new();
        let user = UserId::new();
        for _ in 0..2 {
            let session = SessionId::new();
            for _ in 0..5 {
                hub.subscribe(org, job, session, user).unwrap();
            }
            assert!(hub.subscribe(org, job, session, user).is_err());
        }
        assert!(hub.subscribe(org, job, SessionId::new(), user).is_err());
        for _ in 10..500 {
            hub.subscribe(org, job, SessionId::new(), UserId::new())
                .unwrap();
        }
        assert!(
            hub.subscribe(org, job, SessionId::new(), UserId::new())
                .is_err()
        );
        assert_eq!(hub.open_streams(), 500);
        hub.unsubscribe(1);
        hub.subscribe(org, job, SessionId::new(), UserId::new())
            .unwrap();
        assert_eq!(hub.settings.check_interval, Duration::from_secs(30));
        assert_eq!(hub.settings.retry_after, Duration::from_secs(10));
    }

    #[tokio::test]
    async fn expired_authorization_discards_queued_frames_while_guard_is_pending() {
        use futures_util::StreamExt;
        let (sender, receiver) = mpsc::channel(2);
        for _ in 0..2 {
            sender.try_send(Arc::new(Frame::live())).unwrap();
        }
        let (_pending_guard, terminal) = tokio::sync::oneshot::channel();
        let mut stream = FrameStream {
            deadline: Arc::new(Mutex::new(tokio::time::Instant::now())),
            receiver,
            terminal: Some(terminal),
        };
        assert!(stream.next().await.unwrap().is_ok());
        assert!(sender.is_closed());
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn terminal_control_supersedes_a_full_output_buffer() {
        use futures_util::StreamExt;
        let (sender, receiver) = mpsc::channel(1);
        sender.try_send(Arc::new(Frame::live())).unwrap();
        let (finish, terminal) = tokio::sync::oneshot::channel();
        let mut stream = FrameStream {
            deadline: Arc::new(Mutex::new(
                tokio::time::Instant::now() + Duration::from_secs(30),
            )),
            receiver,
            terminal: Some(terminal),
        };
        finish.send(Some(Frame::ended())).unwrap();
        assert!(stream.next().await.unwrap().is_ok());
        assert!(stream.next().await.is_none());
    }

    #[tokio::test]
    async fn recovery_follows_the_last_readable_batch() {
        let hub = hub();
        let org = OrganizationId::new();
        let job = JobId::new();
        hub.record_poll(Poll {
            horizon: 10,
            ..Default::default()
        });
        let id = hub
            .subscribe(org, job, SessionId::new(), UserId::new())
            .unwrap()
            .id;
        hub.evaluate_delay(Some(1000.0), true);
        assert_eq!(*hub.next_frame(id).await.unwrap(), Frame::delayed());
        let event = |job_id, id| PolledEvent {
            position: Position { tx_id: 10, id },
            organization_id: org,
            job_id,
            kind: EventKind::ApplicationsMoved,
            stage_ids: vec![Uuid::new_v4()],
            application_ids: vec![Uuid::new_v4()],
            created_at: hub.clock.now(),
        };
        let other = JobId::new();
        hub.record_poll(Poll {
            horizon: 11,
            events: (1..=1000).map(|n| event(other, n)).collect(),
            ..Default::default()
        });
        hub.evaluate_delay(None, true);
        hub.record_poll(Poll {
            horizon: 11,
            events: vec![event(job, 1001)],
            ..Default::default()
        });
        hub.evaluate_delay(None, true);
        assert_eq!(
            hub.next_frame(id).await.unwrap().event.as_deref(),
            Some("applications_moved")
        );
        assert_eq!(*hub.next_frame(id).await.unwrap(), Frame::live());
    }

    #[tokio::test]
    async fn only_subscribers_of_the_job_share_a_batch_and_its_cursor() {
        let hub = hub();
        let org = OrganizationId::new();
        let job = JobId::new();
        let subscribe = |org, job| {
            hub.subscribe(org, job, SessionId::new(), UserId::new())
                .unwrap()
                .id
        };
        let first = subscribe(org, job);
        let second = subscribe(org, job);
        let other = subscribe(OrganizationId::new(), job);
        let another_job = subscribe(org, JobId::new());
        let applications = [Uuid::new_v4(), Uuid::new_v4()];
        let stage = Uuid::new_v4();
        let events = applications
            .iter()
            .enumerate()
            .map(|(i, application)| PolledEvent {
                position: Position {
                    tx_id: 10,
                    id: i as i64 + 1,
                },
                organization_id: org,
                job_id: job,
                kind: EventKind::ApplicationsMoved,
                stage_ids: vec![stage],
                application_ids: vec![*application],
                created_at: hub.clock.now(),
            })
            .collect();
        hub.record_poll(Poll {
            events,
            horizon: 11,
            ..Default::default()
        });
        assert!(hub.keep_alive(first).is_none());
        assert!(hub.keep_alive(other).is_some());
        assert!(hub.keep_alive(another_job).is_some());
        let frame = hub.next_frame(first).await.unwrap();
        assert!(Arc::ptr_eq(&frame, &hub.next_frame(second).await.unwrap()));
        assert_eq!(frame.event.as_deref(), Some("applications_moved"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(frame.data.as_ref().unwrap()).unwrap(),
            serde_json::json!({"job_id": job.as_uuid(), "application_ids": applications, "stage_ids": [stage]})
        );
        for message in [frame.as_ref(), &hub.keep_alive(first).unwrap()] {
            assert_eq!(
                hub.open(org, job, message.id.as_ref().unwrap()),
                Some(Position::at_horizon(11))
            );
        }
    }

    #[tokio::test]
    async fn watchdog_cannot_clear_a_held_horizon_and_slow_consumers_resync() {
        let hub = hub();
        hub.evaluate_delay(Some(4.0), true);
        let id = hub
            .subscribe(
                OrganizationId::new(),
                JobId::new(),
                SessionId::new(),
                UserId::new(),
            )
            .unwrap()
            .id;
        hub.evaluate_delay(None, false);
        assert_eq!(*hub.next_frame(id).await.unwrap(), Frame::delayed());
        assert!(hub.keep_alive(id).is_some());
        hub.evaluate_delay(None, true);
        assert_eq!(*hub.next_frame(id).await.unwrap(), Frame::live());
        for _ in 0..=QUEUE_FRAMES / 2 {
            hub.evaluate_delay(Some(4.0), true);
            hub.evaluate_delay(None, true);
        }
        assert_eq!(*hub.next_frame(id).await.unwrap(), Frame::resync());
        assert_eq!(*hub.next_frame(id).await.unwrap(), Frame::live());
        assert!(hub.keep_alive(id).is_some());
    }

    #[tokio::test]
    async fn quiet_keep_alive_advances_only_after_delivery_and_a_frontier_gap_resyncs() {
        let hub = hub();
        let org = OrganizationId::new();
        let job = JobId::new();
        let first = hub
            .subscribe(org, job, SessionId::new(), UserId::new())
            .unwrap()
            .id;
        let second = hub
            .subscribe(org, job, SessionId::new(), UserId::new())
            .unwrap()
            .id;
        let quiet = |horizon, frontier| Poll {
            horizon,
            frontier,
            ..Default::default()
        };
        hub.record_poll(quiet(5, 0));
        let cursor = |id| {
            hub.open(org, job, hub.keep_alive(id).unwrap().id.as_ref().unwrap())
                .unwrap()
        };
        let pending = quiet(30, 5);
        assert_eq!(cursor(first), Position::at_horizon(5));
        hub.record_poll(pending);
        assert_eq!(cursor(first), Position::at_horizon(30));
        hub.record_poll(quiet(50, 31));
        for id in [first, second] {
            assert!(hub.keep_alive(id).is_none());
            assert_eq!(*hub.next_frame(id).await.unwrap(), Frame::resync());
            assert_eq!(cursor(id), Position::at_horizon(50));
        }
        hub.shutdown();
        for id in [first, second] {
            assert_eq!(*hub.next_frame(id).await.unwrap(), Frame::reconnect());
            assert!(hub.next_frame(id).await.is_none());
        }
    }
}
