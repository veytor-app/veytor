//! The interview jobs (AI interviewer spec §6.4, ADR 0026 A6): the deadline of one attempt, the
//! sweep every fifteen minutes, and the notice that a candidate asked for a human interview.
//! Every input holds IDs only. They exist only while the installed interviewer is available.

use std::{num::NonZeroUsize, sync::Arc, time::Duration};

use ats_core::extensions::interviewer::AiInterviewer;
use ats_core::interviews::room::{
    self, ATTEMPT_DEADLINE_JOB, AttemptDeadline, EXPIRE_SWEEP_JOB, OPT_OUT_NOTICE_JOB, OptOutNotice,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use underway::{Job, To};

use crate::supervisor::Supervisor;

/// When [`EXPIRE_SWEEP_JOB`] runs: every fifteen minutes, in UTC.
pub const EXPIRE_SWEEP_SCHEDULE: &str = "0 */15 * * * *[UTC]";
/// How often the worker of [`ATTEMPT_DEADLINE_JOB`] looks for an attempt that is due: a delayed
/// task notifies nobody when it is due.
const DEADLINE_POLL_PERIOD: Duration = Duration::from_secs(2);

/// Input of [`EXPIRE_SWEEP_JOB`]. It carries no data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepInterviews {}

/// The running interview jobs.
pub struct InterviewJobs {
    deadline: Job<AttemptDeadline, ()>,
    sweep: Job<SweepInterviews, ()>,
    opt_out_notice: Job<OptOutNotice, ()>,
}

/// The step error is logged, so it is fixed text.
fn retry(what: &str) -> underway::task::Error {
    underway::task::Error::Retryable(format!("{what} needs a retry"))
}

impl InterviewJobs {
    pub(crate) async fn build(
        pool: PgPool,
        interviewer: Arc<dyn AiInterviewer>,
    ) -> Result<Self, crate::WorkerError> {
        let step = pool.clone();
        let deadline = Job::builder()
            .step(move |_, input: AttemptDeadline| {
                let pool = step.clone();
                async move {
                    room::attempt_deadline(&pool, input)
                        .await
                        .map_err(|_| retry("an interview deadline"))?;
                    To::done()
                }
            })
            .name(ATTEMPT_DEADLINE_JOB)
            .pool(pool.clone())
            .build()
            .await?;
        let step = pool.clone();
        let sweep = Job::builder()
            .step(move |_, SweepInterviews {}| {
                let pool = step.clone();
                async move {
                    room::expire_sweep(&pool)
                        .await
                        .map_err(|_| retry("the interview sweep"))?;
                    To::done()
                }
            })
            .name(EXPIRE_SWEEP_JOB)
            .pool(pool.clone())
            .build()
            .await?;
        let schedule = EXPIRE_SWEEP_SCHEDULE
            .parse()
            .map_err(|_| crate::WorkerError::Schedule)?;
        sweep.schedule(&schedule, &SweepInterviews {}).await?;
        let opt_out_notice = Job::builder()
            .step(move |_, input: OptOutNotice| {
                let interviewer = interviewer.clone();
                async move {
                    interviewer
                        .deliver_opt_out(input)
                        .await
                        .map_err(|_| retry("an opt-out notice"))?;
                    To::done()
                }
            })
            .name(OPT_OUT_NOTICE_JOB)
            .pool(pool)
            .build()
            .await?;
        Ok(Self {
            deadline,
            sweep,
            opt_out_notice,
        })
    }

    pub(crate) fn supervise(&self, supervisor: &mut Supervisor) {
        // As many at a time as Underway's own limit, the number of CPUs.
        let limit = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
        supervisor.add_polled(
            ATTEMPT_DEADLINE_JOB,
            &self.deadline,
            limit,
            DEADLINE_POLL_PERIOD,
        );
        supervisor.add(EXPIRE_SWEEP_JOB, &self.sweep);
        supervisor.add(OPT_OUT_NOTICE_JOB, &self.opt_out_notice);
    }

    /// The [`ATTEMPT_DEADLINE_JOB`] job.
    pub fn deadline(&self) -> &Job<AttemptDeadline, ()> {
        &self.deadline
    }

    /// The [`EXPIRE_SWEEP_JOB`] job, for enqueueing a run outside its schedule.
    pub fn sweep(&self) -> &Job<SweepInterviews, ()> {
        &self.sweep
    }

    /// The [`OPT_OUT_NOTICE_JOB`] job.
    pub fn opt_out_notice(&self) -> &Job<OptOutNotice, ()> {
        &self.opt_out_notice
    }
}
