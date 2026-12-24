//! Keeps the worker and the scheduler of every job running.
//!
//! Underway ends a worker or a scheduler on one database error, and ends a scheduler without an
//! error when another process holds the queue's scheduler lock. Both are started again here until
//! the supervisor is told to stop. A scheduler that stays up through an outage skips ticks, so
//! each scheduler run is also replaced after [`RestartPolicy::renew`]. The next run of a part starts only after the last one ended,
//! so one process never runs two workers of one job. Dropping the [`Supervisor`] stops its jobs.

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use sqlx::PgPool;
use tokio::sync::watch;
use tokio::task::JoinHandle;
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
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(1),
            max: Duration::from_secs(60),
            standby: Duration::from_secs(30),
            renew: Duration::from_secs(5 * 60),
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

type Task = JoinHandle<Result<(), Error>>;
type Launch = Box<dyn FnOnce(&Shared, bool) -> Vec<Task> + Send>;

/// The jobs of one process.
pub(crate) struct Supervisor {
    stop: watch::Sender<bool>,
    ended: Arc<watch::Sender<u64>>,
    policy: RestartPolicy,
    waiting: Vec<(&'static str, Launch)>,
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
        self.register(name, job, None);
    }

    /// [`Self::add`], with a worker that runs at most `limit` tasks at a time. Underway's own
    /// limit is the number of CPUs.
    pub(crate) fn add_capped<I, S>(&mut self, name: &'static str, job: &Job<I, S>, limit: usize)
    where
        I: Serialize + DeserializeOwned + Send + Sync + 'static,
        S: Clone + Send + Sync + 'static,
    {
        self.register(name, job, Some(limit));
    }

    fn register<I, S>(&mut self, name: &'static str, job: &Job<I, S>, limit: Option<usize>)
    where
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
                        async move { running.run().await.map_err(Error::from) },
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
                return run.await?;
            }
            () = expired => {
                halt();
                // Releasing the lock needs the database, so a halted run can take a while.
                let ended = tokio::select! {
                    ended = &mut run => ended,
                    () = stopped(&mut shared.stop) => return run.await?,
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
        let ended = ended.map_err(Error::from).and_then(|result| result);
        let delay = match ended {
            Ok(()) if part == Part::Scheduler => {
                failures = 0;
                let delay = jittered(shared.policy.standby);
                tracing::debug!(queue, ?delay, "another process schedules this queue");
                delay
            }
            ended => {
                failures += 1;
                let delay = jittered(shared.policy.backoff(failures));
                let error = ended.err().map(|err| err.to_string());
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
    use super::*;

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
