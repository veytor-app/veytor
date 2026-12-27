//! Keeps the worker and the scheduler of every job running.
//!
//! Underway ends a worker or a scheduler on one database error, and ends a scheduler without an
//! error when another process holds the queue's scheduler lock. Both are started again here until
//! the supervisor is told to stop. A scheduler that stays up through an outage skips ticks, so
//! each scheduler run is also replaced after [`RestartPolicy::renew`], and a run enqueues once on
//! its start when a tick was missed. The next run of a part starts only after the last one ended,
//! so one process never runs two workers of one job. Dropping the [`Supervisor`] stops its jobs.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use sqlx::PgPool;
use tokio::sync::{oneshot, watch};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::Instant;
use underway::Job;
use underway::job::Error;

use crate::WorkerError;

/// How long to wait before a worker or scheduler that ended starts again.
#[derive(Debug, Clone, Copy)]
pub struct RestartPolicy {
    /// The delay after the first failure. It doubles with each further failure.
    pub initial: Duration,
    /// The longest delay after a failure. A run that lasted this long starts the delays again.
    pub max: Duration,
    /// The delay after a scheduler found its lock held, so it takes over once the holder stops.
    pub standby: Duration,
    /// How long one scheduler run lasts before it is replaced. Underway drops a tick for every
    /// database error its listener reports, so a run that outlived an outage can be days behind.
    pub renew: Duration,
    /// How long a scheduler asked to stop may take to release its lock. Its run is then aborted,
    /// which closes the lock's connection: on a dead one the release would wait for TCP.
    pub halt: Duration,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(60),
            standby: Duration::from_secs(30),
            renew: Duration::from_secs(5 * 60),
            halt: Duration::from_secs(10),
        }
    }
}

impl RestartPolicy {
    /// The delay after the `failures`th consecutive failure, before jitter.
    fn backoff(&self, failures: u32) -> Duration {
        let factor = 2_u32.saturating_pow(failures.saturating_sub(1));
        self.initial.saturating_mul(factor).min(self.max)
    }
}

/// Somewhere between half of `delay` and all of it, so jobs and replicas do not retry together.
fn jittered(delay: Duration) -> Duration {
    let random = uuid::Uuid::new_v4().into_bytes();
    let share = u16::from_le_bytes([random[0], random[1]]);
    let half = delay / 2;
    half + half.mul_f64(f64::from(share) / f64::from(u16::MAX))
}

/// The half of a job a supervised task runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Worker,
    Scheduler,
}

/// What every supervised task shares.
#[derive(Clone)]
struct Shared {
    stop: watch::Receiver<bool>,
    ended: Arc<watch::Sender<u64>>,
    policy: RestartPolicy,
}

/// Resolves when a loop of [`Supervisor::add_loop`] has to return.
pub(crate) type Stop = Pin<Box<dyn Future<Output = ()> + Send>>;

type Task = JoinHandle<Result<(), Error>>;
type Launch = Box<dyn FnOnce(&Shared, bool) -> Vec<Task> + Send>;

/// The jobs of one process.
pub(crate) struct Supervisor {
    stop: watch::Sender<bool>,
    ended: Arc<watch::Sender<u64>>,
    policy: RestartPolicy,
    waiting: Vec<(&'static str, Launch)>,
    loops: Vec<Launch>,
    running: Vec<Task>,
    jobs: Vec<(&'static str, bool)>,
}

impl Supervisor {
    pub(crate) fn new(policy: RestartPolicy) -> Self {
        Self {
            stop: watch::Sender::new(false),
            ended: Arc::new(watch::Sender::new(0)),
            policy,
            waiting: Vec::new(),
            loops: Vec::new(),
            running: Vec::new(),
            jobs: Vec::new(),
        }
    }

    /// Registers `job`, built with the queue name `name` (Underway does not expose it). Nothing
    /// runs before [`Self::start`].
    pub(crate) fn add<I, S>(&mut self, name: &'static str, job: &Job<I, S>)
    where
        I: Serialize + DeserializeOwned + Send + Sync + 'static,
        S: Clone + Send + Sync + 'static,
    {
        self.register(name, job, None, None);
    }

    /// [`Self::add`], with a worker that runs at most `limit` tasks at a time. Underway's own
    /// limit is the number of CPUs.
    pub(crate) fn add_capped<I, S>(&mut self, name: &'static str, job: &Job<I, S>, limit: usize)
    where
        I: Serialize + DeserializeOwned + Send + Sync + 'static,
        S: Clone + Send + Sync + 'static,
    {
        self.register(name, job, Some(limit), None);
    }

    /// [`Self::add_capped`], with a worker that also looks for due tasks every `period`.
    /// Underway's own period is a minute, and a delayed task notifies nobody when it is due.
    pub(crate) fn add_polled<I, S>(
        &mut self,
        name: &'static str,
        job: &Job<I, S>,
        limit: usize,
        period: Duration,
    ) where
        I: Serialize + DeserializeOwned + Send + Sync + 'static,
        S: Clone + Send + Sync + 'static,
    {
        self.register(name, job, Some(limit), Some(period));
    }

    /// Registers a loop that is no queued job: it runs until the future it is given resolves,
    /// however long its work takes, and is started again when it ends or panics before that.
    pub(crate) fn add_loop<L, R>(&mut self, name: &'static str, run: L)
    where
        L: Fn(Stop) -> R + Send + 'static,
        R: Future<Output = ()> + Send + 'static,
    {
        let launch = move |shared: &Shared, _| {
            vec![tokio::spawn(supervise(
                name,
                Part::Worker,
                shared.clone(),
                move || {
                    let (halt, halted) = oneshot::channel::<()>();
                    let running = run(Box::pin(async move {
                        // A dropped sender also means stop.
                        let _ = halted.await;
                    }));
                    (
                        async move {
                            running.await;
                            Ok(())
                        },
                        move || {
                            // An error means the loop has already ended.
                            let _ = halt.send(());
                        },
                    )
                },
            ))]
        };
        self.loops.push(Box::new(launch));
    }

    fn register<I, S>(
        &mut self,
        name: &'static str,
        job: &Job<I, S>,
        limit: Option<usize>,
        period: Option<Duration>,
    ) where
        I: Serialize + DeserializeOwned + Send + Sync + 'static,
        S: Clone + Send + Sync + 'static,
    {
        let job = job.clone();
        let launch = move |shared: &Shared, scheduled: bool| {
            let worker_job = job.clone();
            let mut tasks = vec![tokio::spawn(supervise(
                name,
                Part::Worker,
                shared.clone(),
                move || {
                    let mut worker = worker_job.worker();
                    if let Some(limit) = limit {
                        worker.set_concurrency_limit(limit);
                    }
                    let worker = Arc::new(worker);
                    let running = worker.clone();
                    (
                        async move {
                            match period {
                                Some(period) => {
                                    let millis =
                                        i64::try_from(period.as_millis()).unwrap_or(i64::MAX);
                                    running
                                        .run_every(jiff::Span::new().milliseconds(millis))
                                        .await
                                }
                                None => running.run().await,
                            }
                            .map_err(Error::from)
                        },
                        move || worker.shutdown(),
                    )
                },
            ))];
            if scheduled {
                tasks.push(tokio::spawn(supervise(
                    name,
                    Part::Scheduler,
                    shared.clone(),
                    move || {
                        let scheduler = Arc::new(job.scheduler());
                        let running = scheduler.clone();
                        (
                            async move { running.run().await.map_err(Error::from) },
                            move || scheduler.shutdown(),
                        )
                    },
                )));
            }
            tasks
        };
        self.waiting.push((name, Box::new(launch)));
    }

    /// Starts a worker for every registered job, and a scheduler for every one that has a
    /// schedule recorded in the database.
    pub(crate) async fn start(&mut self, pool: &PgPool) -> Result<(), WorkerError> {
        let scheduled: HashSet<String> =
            sqlx::query_scalar("SELECT task_queue_name FROM underway.task_schedule")
                .fetch_all(pool)
                .await
                .map_err(|err| WorkerError::Queue(err.into()))?
                .into_iter()
                .collect();
        let shared = Shared {
            stop: self.stop.subscribe(),
            ended: self.ended.clone(),
            policy: self.policy,
        };
        for (name, launch) in self.waiting.drain(..) {
            let scheduled = scheduled.contains(name);
            self.jobs.push((name, scheduled));
            self.running.extend(launch(&shared, scheduled));
        }
        for launch in self.loops.drain(..) {
            self.running.extend(launch(&shared, false));
        }
        Ok(())
    }

    /// The number of worker and scheduler runs that ended without a requested shutdown.
    pub(crate) fn ended_runs(&self) -> watch::Receiver<u64> {
        self.ended.subscribe()
    }

    /// The started jobs, each with whether it has a scheduler.
    pub(crate) fn jobs(&self) -> &[(&'static str, bool)] {
        &self.jobs
    }

    /// Asks every job to stop at once, then waits for each. Returns the first error.
    pub(crate) async fn shutdown(self) -> Result<(), Error> {
        self.stop.send_replace(true);
        let mut first_error = None;
        for task in self.running {
            if let Err(err) = task.await.map_err(Error::from).and_then(|result| result) {
                first_error.get_or_insert(err);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

/// Resolves once a stop is requested, or the supervisor is dropped.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    // An error means the sender is gone, which also means stop.
    let _ = stop.wait_for(|stop| *stop).await;
}

/// How a run ended: what it returned, or why its task did not return.
type Ended = Result<Result<(), Error>, JoinError>;

/// Waits for a run that was asked to stop, and aborts one that takes longer than `limit`.
async fn halted(run: &mut Task, limit: Option<Duration>) -> Ended {
    let Some(limit) = limit else {
        return run.await;
    };
    match tokio::time::timeout(limit, &mut *run).await {
        Ok(ended) => ended,
        Err(_) => {
            run.abort();
            run.await
        }
    }
}

/// What to log for a run that failed. A panic message may hold data that must stay out of the
/// log, so a task that did not return gets a fixed text.
fn failure(ended: Ended) -> Option<String> {
    match ended {
        Ok(result) => result.err().map(|err| err.to_string()),
        Err(err) if err.is_panic() => Some("the run panicked".to_owned()),
        Err(_) => Some("the run did not stop in time and was aborted".to_owned()),
    }
}

/// The result of the run a shutdown waited for. A task that did not return is logged here, so
/// that its panic message does not reach the caller's log.
fn stopped_run(queue: &'static str, part: Part, ended: Ended) -> Result<(), Error> {
    ended.unwrap_or_else(|err| {
        let error = failure(Err(err));
        tracing::error!(queue, ?part, ?error, "job did not stop cleanly");
        Ok(())
    })
}

/// Runs what `launch` builds, again and again, until a stop is requested. `launch` returns one
/// run and the way to ask that run to stop.
async fn supervise<L, R, H>(
    queue: &'static str,
    part: Part,
    mut shared: Shared,
    launch: L,
) -> Result<(), Error>
where
    L: Fn() -> (R, H) + Send,
    R: Future<Output = Result<(), Error>> + Send + 'static,
    H: FnOnce() + Send,
{
    let mut failures = 0;
    // A worker finishes its running tasks, however long they take.
    let limit = match part {
        Part::Scheduler => Some(shared.policy.halt),
        Part::Worker => None,
    };
    while !*shared.stop.borrow() {
        let started = Instant::now();
        let (run, halt) = launch();
        // A task of its own, so that a panic ends the run and not the supervision.
        let mut run = tokio::spawn(run);
        let lifetime = jittered(shared.policy.renew);
        let expired = async move {
            match part {
                Part::Scheduler => tokio::time::sleep(lifetime).await,
                Part::Worker => std::future::pending().await,
            }
        };
        let ended = tokio::select! {
            ended = &mut run => ended,
            () = stopped(&mut shared.stop) => {
                halt();
                return stopped_run(queue, part, halted(&mut run, limit).await);
            }
            () = expired => {
                halt();
                // Releasing the lock needs the database, so a halted run can take a while.
                let ended = tokio::select! {
                    ended = halted(&mut run, limit) => ended,
                    () = stopped(&mut shared.stop) => {
                        return stopped_run(queue, part, halted(&mut run, limit).await);
                    }
                };
                if matches!(ended, Ok(Ok(()))) {
                    failures = 0;
                    continue;
                }
                ended
            }
        };
        if started.elapsed() >= shared.policy.max {
            failures = 0;
        }
        let delay = match ended {
            Ok(Ok(())) if part == Part::Scheduler => {
                failures = 0;
                let delay = jittered(shared.policy.standby);
                tracing::debug!(queue, ?delay, "another process schedules this queue");
                delay
            }
            ended => {
                failures += 1;
                let delay = jittered(shared.policy.backoff(failures));
                let error = failure(ended);
                tracing::error!(queue, ?part, ?error, ?delay, "job ended; starting it again");
                delay
            }
        };
        shared.ended.send_modify(|runs| *runs += 1);
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            // Also when the supervisor was dropped, which leaves the flag unset.
            () = stopped(&mut shared.stop) => return Ok(()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fmt::{Debug, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tracing::field::{Field, Visit};
    use tracing::span;

    use super::*;

    thread_local! {
        /// The fields of every event this thread logged.
        static LOGGED: RefCell<String> = const { RefCell::new(String::new()) };
    }

    /// Writes into [`LOGGED`]. It is the global subscriber: one set for a thread only would miss
    /// a callsite that a parallel test reached first.
    struct Log;

    impl Visit for Log {
        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            LOGGED.with_borrow_mut(|log| {
                let _ = writeln!(log, "{field}={value:?}");
            });
        }
    }

    impl tracing::Subscriber for Log {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
            span::Id::from_u64(1)
        }
        fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
        fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            event.record(&mut Log);
        }
        fn enter(&self, _: &span::Id) {}
        fn exit(&self, _: &span::Id) {}
    }

    /// What the supervisor logs when a worker run ends as `run` does.
    async fn logged<R>(run: fn() -> R) -> String
    where
        R: Future<Output = Result<(), Error>> + Send + 'static,
    {
        // An error means another test of this binary installed it.
        let _ = tracing::subscriber::set_global_default(Log);
        let stop = watch::Sender::new(false);
        let ended = Arc::new(watch::Sender::new(0));
        let mut runs = ended.subscribe();
        let shared = Shared {
            stop: stop.subscribe(),
            ended,
            policy: RestartPolicy::default(),
        };
        tokio::select! {
            _ = supervise("test", Part::Worker, shared, move || (run(), || {})) => {}
            _ = runs.changed() => {}
        }
        LOGGED.take()
    }

    #[tokio::test]
    async fn a_panic_is_logged_without_its_message() {
        let text = logged(|| async { panic!("secret-candidate-name") }).await;
        assert!(text.contains("the run panicked"), "{text}");
        assert!(!text.contains("secret-candidate-name"), "{text}");
    }

    #[tokio::test]
    async fn an_error_is_logged_with_its_text() {
        let text = logged(|| async { Err(Error::Database(sqlx::Error::PoolClosed)) }).await;
        assert!(
            text.contains(&sqlx::Error::PoolClosed.to_string()),
            "{text}"
        );
    }

    /// Counts the runs that are alive.
    struct Alive(Arc<AtomicUsize>);

    impl Drop for Alive {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_scheduler_that_ignores_its_halt_is_aborted_before_the_next_one_starts() {
        let alive = Arc::new(AtomicUsize::new(0));
        let (launched, mut launches) = tokio::sync::mpsc::unbounded_channel();
        let stop = watch::Sender::new(false);
        let shared = Shared {
            stop: stop.subscribe(),
            ended: Arc::new(watch::Sender::new(0)),
            policy: RestartPolicy::default(),
        };
        let counted = alive.clone();
        let supervision = tokio::spawn(supervise("test", Part::Scheduler, shared, move || {
            let _ = launched.send(counted.fetch_add(1, Ordering::SeqCst));
            let guard = Alive(counted.clone());
            let run = async move {
                let _guard = guard;
                std::future::pending::<Result<(), Error>>().await
            };
            (run, || {})
        }));

        for _ in 0..3 {
            assert_eq!(launches.recv().await, Some(0), "one run at a time");
        }
        stop.send_replace(true);
        supervision.await.expect("supervision").expect("stopped");
        assert_eq!(alive.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_delay_doubles_up_to_the_cap_and_jitter_stays_below_it() {
        let policy = RestartPolicy::default();
        assert_eq!(policy.backoff(1), Duration::from_secs(1));
        assert_eq!(policy.backoff(4), Duration::from_secs(8));
        assert_eq!(policy.backoff(7), Duration::from_secs(60));
        assert_eq!(policy.backoff(u32::MAX), Duration::from_secs(60));
        for _ in 0..100 {
            let delay = jittered(policy.max);
            assert!(delay >= policy.max / 2 && delay <= policy.max);
        }
    }
}
