//! Blind scorecards, with visibility enforced at the core boundary.

pub mod templates;

use crate::db::DbError;
use crate::jobs::{JobStatus, drafts::JobIssue};

#[derive(Debug, thiserror::Error)]
pub enum ScorecardError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("scorecard resource not found")]
    NotFound,
    #[error("templates cannot change in the job's current status")]
    JobState(JobStatus),
    #[error("invalid scorecard fields")]
    Invalid(Vec<JobIssue>),
}
