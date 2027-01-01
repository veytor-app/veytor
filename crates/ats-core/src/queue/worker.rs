//! Worker lifecycle over the fixed queue operations: claim or reclaim, run under the
//! execution budget while renewing the lease, then complete, fail or defer. A lost lease
//! abandons the work without touching task state.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use serde_json::Value;
use uuid::Uuid;

use super::{
    AssessmentFinalization, AssessmentInvitation, OrdinaryQueue, ProtectedQueueRuntime, QueueLease,
};
use crate::db::DbError;

type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The fixed operations a worker needs. The protected runtime and the deterministic adapter
/// implement it, so the lifecycle is tested without a database.
pub trait QueueBackend: Send + Sync {
    fn claim(&self, queue: OrdinaryQueue) -> Boxed<'_, Result<Option<QueueLease>, DbError>>;
    fn reclaim(&self, queue: OrdinaryQueue) -> Boxed<'_, Result<Option<QueueLease>, DbError>>;
    fn renew<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>>;
    fn complete<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>>;
    fn fail<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>>;
    fn defer<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>>;
}

impl QueueBackend for ProtectedQueueRuntime {
    fn claim(&self, queue: OrdinaryQueue) -> Boxed<'_, Result<Option<QueueLease>, DbError>> {
        Box::pin(ProtectedQueueRuntime::claim(self, queue, None))
    }
    fn reclaim(&self, queue: OrdinaryQueue) -> Boxed<'_, Result<Option<QueueLease>, DbError>> {
        Box::pin(ProtectedQueueRuntime::reclaim(self, queue, None))
    }
    fn renew<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>> {
        Box::pin(ProtectedQueueRuntime::renew(self, lease))
    }
    fn complete<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>> {
        Box::pin(ProtectedQueueRuntime::complete(self, lease))
    }
    fn fail<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>> {
        Box::pin(ProtectedQueueRuntime::fail(self, lease))
    }
    fn defer<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>> {
        Box::pin(ProtectedQueueRuntime::defer(self, lease))
    }
}

/// What a handler decided about its attempt.
/// The same protected lease lifecycle with a tenant scope for both new and expired work.
pub struct OrganizationQueue<'a> {
    runtime: &'a ProtectedQueueRuntime,
    organization: uuid::Uuid,
}

impl ProtectedQueueRuntime {
    pub fn for_organization(&self, organization: uuid::Uuid) -> OrganizationQueue<'_> {
        OrganizationQueue {
            runtime: self,
            organization,
        }
    }
}

impl QueueBackend for OrganizationQueue<'_> {
    fn claim(&self, queue: OrdinaryQueue) -> Boxed<'_, Result<Option<QueueLease>, DbError>> {
        Box::pin(self.runtime.claim(queue, Some(self.organization)))
    }
    fn reclaim(&self, queue: OrdinaryQueue) -> Boxed<'_, Result<Option<QueueLease>, DbError>> {
        Box::pin(self.runtime.reclaim(queue, Some(self.organization)))
    }
    fn renew<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>> {
        Box::pin(self.runtime.renew(lease))
    }
    fn complete<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>> {
        Box::pin(self.runtime.complete(lease))
    }
    fn fail<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>> {
        Box::pin(self.runtime.fail(lease))
    }
    fn defer<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>> {
        Box::pin(self.runtime.defer(lease))
    }
}

/// What a handler decided about its attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// No task was available.
    Idle,
    Completed,
    Failed,
    Deferred,
    /// The lease was lost or renewal was refused; the work was abandoned and no state changed.
    Abandoned,
}

/// Business work for one leased task. `Ok(true)` completes, `Ok(false)` defers without
/// charging the attempt, and `Err` fails the attempt.
pub trait QueueHandler: Send + Sync {
    fn handle<'a>(&'a self, input: &'a Value) -> Boxed<'a, Result<bool, ()>>;
}

/// Runs at most one task: reclaim a stale attempt first, otherwise claim a due one.
pub async fn run_one(
    backend: &dyn QueueBackend,
    queue: OrdinaryQueue,
    handler: &dyn QueueHandler,
) -> Result<RunOutcome, DbError> {
    // Start the budget before either database operation.
    let begun = tokio::time::Instant::now();
    let lease = match backend.reclaim(queue).await? {
        Some(lease) => lease,
        None => match backend.claim(queue).await? {
            Some(lease) => lease,
            None => return Ok(RunOutcome::Idle),
        },
    };
    let work = handler.handle(lease.input());
    run_lease(backend, &lease, work, begun).await
}

/// Canonical work handed to an assessment worker after its protected claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssessmentWork {
    Invitation(AssessmentInvitation),
    Finalize(AssessmentFinalization),
    Sweep,
    Overdue,
}

pub trait AssessmentHandler: Send + Sync {
    /// Follow the ordinary success, deferral and failure contract. A worker losing
    /// invitation capability before its domain claim returns Ok(false).
    fn handle(&self, work: AssessmentWork) -> Boxed<'_, Result<bool, ()>>;
}

/// Run one assessment dispatch using the same lease lifecycle as ordinary work.
/// The runtime enforces organization and fleet bindings for both claim and reclaim.
pub async fn run_assessment(
    runtime: &ProtectedQueueRuntime,
    queue: OrdinaryQueue,
    organization: Option<Uuid>,
    handler: &dyn AssessmentHandler,
) -> Result<RunOutcome, DbError> {
    if !OrdinaryQueue::ASSESSMENTS.contains(&queue) {
        return Err(DbError::Query("expected an assessment queue".into()));
    }
    let begun = tokio::time::Instant::now();
    let lease = match runtime.reclaim(queue, organization).await? {
        Some(lease) => lease,
        None => match runtime.claim(queue, organization).await? {
            Some(lease) => lease,
            None => return Ok(RunOutcome::Idle),
        },
    };
    let work = async {
        let input = lease.input();
        let work = match queue {
            OrdinaryQueue::AssessmentInvitation => {
                AssessmentWork::Invitation(serde_json::from_value(input.clone()).map_err(|_| ())?)
            }
            OrdinaryQueue::AssessmentFinalize => {
                AssessmentWork::Finalize(serde_json::from_value(input.clone()).map_err(|_| ())?)
            }
            OrdinaryQueue::AssessmentSweep => AssessmentWork::Sweep,
            OrdinaryQueue::AssessmentOverdue => AssessmentWork::Overdue,
            _ => return Err(()),
        };
        handler.handle(work).await
    };
    run_lease(runtime, &lease, work, begun).await
}

async fn run_lease(
    backend: &dyn QueueBackend,
    lease: &QueueLease,
    work: impl Future<Output = Result<bool, ()>> + Send,
    begun: tokio::time::Instant,
) -> Result<RunOutcome, DbError> {
    tokio::pin!(work);
    // The deadline falls one safety margin before the lease ends, so the failure lands while the
    // lease still holds and the attempt is charged with backoff instead of being reclaimed.
    let margin = (lease.heartbeat() / 3).min(lease.execution_budget() / 2);
    let deadline = tokio::time::sleep_until(begun + lease.execution_budget() - margin);
    tokio::pin!(deadline);
    // Renew at a third of the lease so a renewal always lands before the lease expires, even
    // after a slow round trip.
    let mut beat =
        tokio::time::interval((lease.heartbeat() / 3).max(std::time::Duration::from_millis(1)));
    beat.tick().await;
    let result = loop {
        tokio::select! {
            result = &mut work => break Some(result),
            () = &mut deadline => break None,
            _ = beat.tick() => {
                if !backend.renew(lease).await? {
                    return Ok(RunOutcome::Abandoned);
                }
            }
        }
    };
    let (changed, outcome) = match result {
        Some(Ok(true)) => (backend.complete(lease).await?, RunOutcome::Completed),
        Some(Ok(false)) => (backend.defer(lease).await?, RunOutcome::Deferred),
        Some(Err(())) | None => (backend.fail(lease).await?, RunOutcome::Failed),
    };
    Ok(if changed {
        outcome
    } else {
        RunOutcome::Abandoned
    })
}

/// In-memory queue with the protected adapter's lease semantics: one active attempt per
/// task, and a mutation by an old attempt changes nothing.
#[derive(Debug, Default)]
pub struct DeterministicQueue {
    state: Mutex<State>,
    budget: std::time::Duration,
    heartbeat: std::time::Duration,
}

#[derive(Debug, Default)]
struct State {
    pending: VecDeque<(Uuid, i32, Value)>,
    active: Option<(Uuid, i32, Uuid)>,
    completed: Vec<Uuid>,
    failed: Vec<Uuid>,
}

impl DeterministicQueue {
    pub fn new(budget: std::time::Duration, heartbeat: std::time::Duration) -> Self {
        Self {
            state: Mutex::default(),
            budget,
            heartbeat,
        }
    }

    pub fn enqueue(&self, input: Value) -> Uuid {
        let id = Uuid::new_v4();
        self.state.lock().unwrap().pending.push_back((id, 0, input));
        id
    }

    pub fn completed(&self) -> Vec<Uuid> {
        self.state.lock().unwrap().completed.clone()
    }

    pub fn failed(&self) -> Vec<Uuid> {
        self.state.lock().unwrap().failed.clone()
    }

    pub fn pending(&self) -> usize {
        self.state.lock().unwrap().pending.len()
    }

    fn take(&self, queue: OrdinaryQueue) -> Option<QueueLease> {
        let mut state = self.state.lock().unwrap();
        if state.active.is_some() {
            return None;
        }
        let (id, attempts, input) = state.pending.pop_front()?;
        let attempt = attempts + 1;
        let lease = QueueLease::synthetic(queue, id, attempt, input, self.budget, self.heartbeat);
        state.active = Some((id, attempt, lease.token));
        Some(lease)
    }

    fn finish(&self, lease: &QueueLease, to: fn(&mut State, &QueueLease)) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.active != Some((lease.task, lease.attempt, lease.token)) {
            return false;
        }
        state.active = None;
        to(&mut state, lease);
        true
    }
}

impl QueueBackend for DeterministicQueue {
    fn claim(&self, queue: OrdinaryQueue) -> Boxed<'_, Result<Option<QueueLease>, DbError>> {
        Box::pin(async move { Ok(self.take(queue)) })
    }
    fn reclaim(&self, _: OrdinaryQueue) -> Boxed<'_, Result<Option<QueueLease>, DbError>> {
        Box::pin(async { Ok(None) })
    }
    fn renew<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>> {
        Box::pin(async move {
            Ok(self.state.lock().unwrap().active == Some((lease.task, lease.attempt, lease.token)))
        })
    }
    fn complete<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>> {
        Box::pin(async move { Ok(self.finish(lease, |s, l| s.completed.push(l.task))) })
    }
    fn fail<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>> {
        Box::pin(async move { Ok(self.finish(lease, |s, l| s.failed.push(l.task))) })
    }
    fn defer<'a>(&'a self, lease: &'a QueueLease) -> Boxed<'a, Result<bool, DbError>> {
        Box::pin(async move {
            Ok(self.finish(lease, |s, l| {
                s.pending
                    .push_front((l.task, l.attempt - 1, l.input.clone()))
            }))
        })
    }
}
