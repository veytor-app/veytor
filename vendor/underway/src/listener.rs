//! One notification listener for every worker and scheduler of a process.
//!
//! A [`Worker`](crate::worker::Worker) or a scheduler opens a listener of its own unless it is
//! given a [`SharedListener`], which holds one connection for all of them.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use serde::Deserialize;
use sqlx::{
    postgres::{PgListener, PgNotification},
    PgPool,
};
use tokio::{sync::watch, task::AbortHandle};
use tokio_util::sync::CancellationToken;

use crate::{queue::shutdown_channel, worker::ErrorBackoff};

const TASK_CHANGE_CHANNEL: &str = "task_change";

/// Listens for task changes and for the shutdown on one connection, and passes each to the
/// subscribers it concerns.
///
/// The listener stops when its pool closes, or when its last clone is dropped.
#[derive(Clone, Debug)]
pub struct SharedListener {
    handle: Arc<Handle>,
}

#[derive(Debug)]
struct Handle {
    state: Arc<State>,
    listening: AbortHandle,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.listening.abort();
    }
}

/// Counters, not queues: a subscriber that is slow finds one higher number, and holds up nobody.
#[derive(Debug, Default)]
struct State {
    tasks: Mutex<HashMap<String, watch::Sender<u64>>>,
    shutdowns: watch::Sender<u64>,
    closed: CancellationToken,
}

#[derive(Deserialize)]
struct TaskChange {
    #[serde(rename = "task_queue_name")]
    queue_name: String,
}

impl State {
    fn tasks(&self) -> MutexGuard<'_, HashMap<String, watch::Sender<u64>>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn dispatch(&self, notification: &PgNotification) {
        if notification.channel() == shutdown_channel() {
            self.shutdowns.send_modify(|count| *count += 1);
            return;
        }
        match serde_json::from_str::<TaskChange>(notification.payload()) {
            Ok(change) => {
                if let Some(queue) = self.tasks().get(&change.queue_name) {
                    queue.send_modify(|count| *count += 1);
                }
            }
            Err(err) => tracing::error!(%err, "Invalid task change payload; ignoring"),
        }
    }

    /// Makes every subscriber look at its queue.
    fn wake_all(&self) {
        for queue in self.tasks().values() {
            queue.send_modify(|count| *count += 1);
        }
    }
}

/// What a subscriber hears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// The queue changed this many times since the last signal.
    Tasks(u64),
    /// A shutdown was asked for.
    Shutdown,
    /// The pool closed, and nothing more will be heard.
    Closed,
}

/// The signals of one queue.
#[derive(Debug)]
pub struct Subscription {
    tasks: watch::Receiver<u64>,
    seen: u64,
    shutdowns: watch::Receiver<u64>,
    closed: CancellationToken,
}

impl Subscription {
    /// The next signal. It is cancel safe.
    pub async fn next(&mut self) -> Signal {
        tokio::select! {
            biased;
            Ok(()) = self.shutdowns.changed() => Signal::Shutdown,
            Ok(()) = self.tasks.changed() => {
                let count = *self.tasks.borrow_and_update();
                let changes = count - self.seen;
                self.seen = count;
                Signal::Tasks(changes)
            }
            () = self.closed.cancelled() => Signal::Closed,
        }
    }

    /// Waits for a shutdown, and for nothing else.
    pub(crate) async fn shutdown(&mut self) {
        if self.shutdowns.changed().await.is_err() {
            std::future::pending().await
        }
    }
}

impl SharedListener {
    /// Listens on a connection of `pool`, and returns once it does.
    ///
    /// # Errors
    ///
    /// This function returns an error if the database cannot be listened to.
    pub async fn start(pool: &PgPool) -> Result<Self, sqlx::Error> {
        let listener = listen(pool).await?;
        let state = Arc::new(State::default());
        let listening = tokio::spawn(run(state.clone(), pool.clone(), listener)).abort_handle();
        Ok(Self {
            handle: Arc::new(Handle { state, listening }),
        })
    }

    /// The signals of the queue `queue_name` from now on.
    pub fn subscribe(&self, queue_name: &str) -> Subscription {
        let state = &self.handle.state;
        let tasks = state
            .tasks()
            .entry(queue_name.to_owned())
            .or_default()
            .subscribe();
        let seen = *tasks.borrow();
        Subscription {
            tasks,
            seen,
            shutdowns: state.shutdowns.subscribe(),
            closed: state.closed.clone(),
        }
    }
}

async fn listen(pool: &PgPool) -> Result<PgListener, sqlx::Error> {
    let mut listener = PgListener::connect_with(pool).await?;
    // A lost connection is replaced here, so that the subscribers are woken after it.
    listener.eager_reconnect(false);
    listener
        .listen_all([shutdown_channel(), TASK_CHANGE_CHANNEL])
        .await?;
    Ok(listener)
}

async fn run(state: Arc<State>, pool: PgPool, listener: PgListener) {
    let mut listener = Some(listener);
    let mut backoff = ErrorBackoff::new();
    while !pool.is_closed() {
        let Some(current) = listener.as_mut() else {
            tokio::select! {
                () = pool.close_event() => break,
                () = tokio::time::sleep(backoff.next_pause()) => {}
            }
            match listen(&pool).await {
                Ok(new) => {
                    listener = Some(new);
                    // Notifications sent while nothing listened are lost.
                    state.wake_all();
                }
                Err(err) => tracing::error!(%err, "Postgres notification error"),
            }
            continue;
        };
        match current.try_recv().await {
            Ok(Some(notification)) => {
                backoff.reset();
                state.dispatch(&notification);
            }
            Ok(None) => {
                tracing::error!("Postgres notification connection lost");
                listener = None;
            }
            Err(err) => {
                tracing::error!(%err, "Postgres notification error");
                listener = None;
            }
        }
    }
    state.closed.cancel();
}
