//! The queues of the resume and scoring jobs (resume matching spec §§6.1, 7.6, 7.11). Every input holds IDs only.

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::db::DbError;

/// Underway queue that parses one resume.
pub const PARSE_RESUME_QUEUE: &str = "resumes.parse";
/// Underway queue that deletes a candidate's AI-derived resume data of a grant no longer active.
pub const PURGE_AI_DERIVED_QUEUE: &str = "resumes.purge_ai_derived";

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

/// The result of an enqueue.
pub type Enqueued<'a> = Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;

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
}
