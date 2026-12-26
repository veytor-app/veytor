//! The queues of the resume and scoring jobs (resume matching spec §§6.1, 7.6, 7.11). Every input holds IDs only.

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use underway::task::RetryPolicy;
use uuid::Uuid;

use crate::db::DbError;

/// Underway queue that parses one resume.
pub const PARSE_RESUME_QUEUE: &str = "resumes.parse";
/// Underway queue that deletes a candidate's AI-derived resume data of a grant no longer active.
pub const PURGE_AI_DERIVED_QUEUE: &str = "resumes.purge_ai_derived";

/// Underway queue of the daily repair of what a lost purge or a missing parse left behind.
pub const RECOVER_RESUMES_QUEUE: &str = "resumes.recover";

/// The tries of one purge; after them the daily recovery queues a new one.
pub fn purge_retry_policy() -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(5)
        .initial_interval_ms(30_000)
        .max_interval_ms(900_000)
        .backoff_coefficient(3.0)
        .build()
}

/// Where a recovery run continues. The default starts a run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoverResumesInput {
    pub organization_id: Option<Uuid>,
    pub after_candidate_id: Option<Uuid>,
}

/// The identity of one parse to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParseResumeInput {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub candidate_id: Uuid,
    pub parse_id: Uuid,
}

/// The candidate whose AI-derived data a purge checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeAiDerivedInput {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub candidate_id: Uuid,
}

/// Underway queue that scores one application.
pub const EVALUATE_FIT_QUEUE: &str = "fit.evaluate_application";
/// Underway queue that finds the applications of a job to score again.
pub const REEVALUATE_FIT_QUEUE: &str = "fit.reevaluate_job";
/// Underway queue of `explain_application_fit_job`.
pub const EXPLAIN_FIT_QUEUE: &str = "fit.explain_application";

/// The application to score.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvaluateFitInput {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub application_id: Uuid,
    /// A pass over a job or an organization asked for this run, so its first score records no
    /// board event (pipeline spec 7.10).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_bulk: bool,
}

/// The application whose score is explained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplainFitInput {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub application_id: Uuid,
}

/// The job that opened or whose criteria changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReevaluateFitInput {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub job_id: Uuid,
}

/// Underway queue that fans a re-score of one job out to its applications.
pub const RESCORE_JOB_QUEUE: &str = "fit.rescore_job";
/// Underway queue that scores one application again from its stored vectors.
pub const RESCORE_APPLICATION_QUEUE: &str = "fit.rescore_application";

/// Underway queue of one recovery pass of a re-score run.
pub const RECOVER_RESCORE_QUEUE: &str = "fit.recover_rescore_run";

/// Underway queue that looks for one organization's scores of another embedding configuration.
pub const RESCORE_ORGANIZATION_QUEUE: &str = "fit.rescore_organization";

/// The organization to look through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RescoreOrganizationInput {
    pub organization_id: Uuid,
    /// The `digest(0)` of the configuration that a stored change asks the scan for (ADR 0016
    /// A4). `None` for the sweep.
    pub target: Option<String>,
}

/// One run of the re-score: a job and its pair of versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RescoreJobInput {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub job_id: Uuid,
    pub calibration_version: i32,
    pub match_settings_version: i32,
}

/// The result of an enqueue.
pub type Enqueued<'a> = Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;

/// The result of an enqueue that a live task can absorb: whether it wrote one.
pub type EnqueuedIfAbsent<'a> = Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>>;

/// The result of an enqueue of many that live tasks can absorb: the applications it wrote for.
pub type EnqueuedOfMany<'a> = Pin<Box<dyn Future<Output = Result<Vec<Uuid>, DbError>> + Send + 'a>>;

/// The answer of [`ResumeQueue::parse_is_live`].
pub type Liveness<'a> = Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>>;

/// Transactional producer of the resume jobs. The caller keeps its tenant transaction.
pub trait ResumeQueue: Send + Sync {
    fn parse<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a ParseResumeInput,
    ) -> Enqueued<'a>;

    fn purge<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a PurgeAiDerivedInput,
    ) -> Enqueued<'a>;

    /// Whether a job of this parse is unfinished: waiting, running, or between retries.
    fn parse_is_live<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a ParseResumeInput,
    ) -> Liveness<'a>;

    fn evaluate_fit<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a EvaluateFitInput,
    ) -> Enqueued<'a>;

    fn reevaluate_fit<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a ReevaluateFitInput,
    ) -> Enqueued<'a>;

    fn explain_fit<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a ExplainFitInput,
    ) -> Enqueued<'a>;

    fn rescore_job<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a RescoreJobInput,
        key: &'a str,
    ) -> Enqueued<'a>;

    /// A live task with the same `key` absorbs it.
    fn recover_rescore_run<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a RescoreJobInput,
        key: &'a str,
    ) -> Enqueued<'a>;

    /// With a `key`, a live task of the same key absorbs it.
    fn rescore_organization<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a RescoreOrganizationInput,
        key: Option<&'a str>,
    ) -> Enqueued<'a>;

    /// Like [`Self::evaluate_fit`], unless a live task holds `key`. Answers whether it wrote one.
    fn evaluate_fit_if_absent<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a EvaluateFitInput,
        key: &'a str,
    ) -> EnqueuedIfAbsent<'a>;

    /// [`Self::evaluate_fit_if_absent`] for many tasks, each under its own key, in a number of
    /// statements that does not depend on them. Returns the applications whose task it wrote.
    /// Do not call it inside a savepoint: a task written there is not reported as written.
    fn evaluate_fits_if_absent<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        tasks: &'a [(EvaluateFitInput, String)],
    ) -> EnqueuedOfMany<'a>;

    /// The children of one batch of a fan-out, each with its key, in one statement: the batch
    /// holds the job gate. A live task with the same key absorbs its child, and so does a child of
    /// the same application that was never started, whatever its versions: the key's first part
    /// is the application.
    fn rescore_applications<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        children: &'a [(EvaluateFitInput, String)],
    ) -> Enqueued<'a>;
}
