//! Blind scorecards, with visibility enforced at the core boundary.
//!
//! The candidate export viewer and its constructor are private to the visibility module.
//! ```compile_fail
//! use ats_core::scorecards::visibility::provider::CandidateViewer;
//! let _ = CandidateViewer::resolve;
//! ```

mod statuses;
#[cfg(all(test, feature = "test-support"))]
pub(crate) use statuses::{FEEDBACK_BY_JOB, FEEDBACK_LATENCY};
pub(crate) use statuses::{FeedbackScope, feedback_by_job, feedback_latency};
pub mod templates;
mod visibility;

pub use statuses::{
    PanelMember, PanelUser, RequestStage, ScorecardRequest, ScorecardRequestPage, Status,
    list_requests,
};
pub use visibility::provider::ExportedSubmission;

/// Only the caller's panel memberships and their status, without scorecard content.
pub async fn panel_statuses(
    tx: &mut crate::tenancy::TenantTx,
    unit: crate::ids::BusinessUnitId,
    application: ApplicationId,
    user: UserId,
) -> Result<Vec<(PipelineStageId, Status)>, DbError> {
    statuses::panel(tx, unit, application)
        .await?
        .into_iter()
        .filter(|row| row.user() == user)
        .map(|row| Ok((row.stage(), row.status()?)))
        .collect()
}
pub(crate) use visibility::provider::PROVIDER;
pub(crate) use visibility::user_permissions;
pub use visibility::{
    ApplicationScorecards, ScorecardCandidate, ScorecardJob, StageScorecards, VisibleSubmission,
    panel, submission, view, visible_for,
};

use crate::db::DbError;
use crate::ids::{ApplicationId, PipelineStageId, UserId};
use crate::jobs::{JobStatus, drafts::JobIssue};
use crate::privacy::audit::TraceId;
use crate::repo::candidates::CreatedBy;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum ScorecardError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("scorecard resource not found")]
    NotFound,
    #[error("forbidden")]
    Forbidden,
    #[error("not a panelist")]
    NotPanelist,
    #[error("scorecard already submitted")]
    AlreadySubmitted,
    #[error("candidate anonymized")]
    Anonymized,
    #[error("pipeline conflict: {0}")]
    Conflict(&'static str),
    #[error("templates cannot change in the job's current status")]
    JobState(JobStatus),
    #[error("invalid scorecard request cursor")]
    MalformedCursor,
    #[error("invalid scorecard fields")]
    Invalid(Vec<JobIssue>),
}

impl From<sqlx::Error> for ScorecardError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

pub struct PanelChange {
    pub application: ApplicationId,
    pub stage: PipelineStageId,
    pub user_ids: Vec<UserId>,
    pub requested_by: CreatedBy,
    pub at: Timestamp,
    pub trace_id: Option<TraceId>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = ScorecardRecommendation)]
pub enum Recommendation {
    StrongNo,
    No,
    Yes,
    StrongYes,
}

impl Recommendation {
    fn as_str(self) -> &'static str {
        match self {
            Self::StrongNo => "strong_no",
            Self::No => "no",
            Self::Yes => "yes",
            Self::StrongYes => "strong_yes",
        }
    }

    fn parse(value: &str) -> Result<Self, DbError> {
        match value {
            "strong_no" => Ok(Self::StrongNo),
            "no" => Ok(Self::No),
            "yes" => Ok(Self::Yes),
            "strong_yes" => Ok(Self::StrongYes),
            _ => Err(DbError::Query(
                "invalid stored scorecard recommendation".into(),
            )),
        }
    }
}

#[derive(Clone, Deserialize, Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = ScorecardRating)]
pub struct Rating {
    #[schema(value_type = String, format = "uuid")]
    pub attribute_id: Uuid,
    #[serde(default)]
    pub rating: Option<Recommendation>,
    #[serde(default)]
    pub note: Option<String>,
}

pub struct Submission {
    pub application: ApplicationId,
    pub stage: PipelineStageId,
    pub ratings: Vec<Rating>,
    pub recommendation: Recommendation,
    pub notes: Option<String>,
    pub trace_id: Option<TraceId>,
    pub at: Timestamp,
}

fn invalid(pointer: impl Into<String>, code: &'static str, message: &'static str) -> JobIssue {
    JobIssue {
        pointer: pointer.into(),
        code,
        message,
    }
}
