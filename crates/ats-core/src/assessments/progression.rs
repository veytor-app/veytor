//! Automatic progression at finalization (assessments §7.8, ADR 0013 A3).

use super::{scoring::Score, templates::TemplateKind};
use crate::ids::{PipelineStageId, StageTransitionId};
use crate::jobs::JobStatus;

/// Read under the finalizer's application, submission, job and stage locks.
/// Positions use the pipeline's C collation. A return to the original stage
/// still has a different transition ID.
pub struct LockedPipeline<'a> {
    pub invited_transition: StageTransitionId,
    pub latest_transition: StageTransitionId,
    pub current_position: &'a str,
    pub target: PipelineStageId,
    pub target_position: &'a str,
    pub target_category: &'a str,
    pub target_archived: bool,
    pub job_status: JobStatus,
    pub held: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progression {
    Incomplete,
    Knockout,
    NotPassed,
    StageLeft,
    TargetUnavailable,
    JobNotOpen,
    Held,
    Advanced(PipelineStageId),
}

impl Progression {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Incomplete => "incomplete",
            Self::Knockout => "knockout",
            Self::NotPassed => "not_passed",
            Self::StageLeft => "stage_left",
            Self::TargetUnavailable => "target_unavailable",
            Self::JobNotOpen => "job_not_open",
            Self::Held => "held",
            Self::Advanced(_) => "advanced",
        }
    }
}

/// Only a configured, scored assessment has an outcome. With a threshold,
/// the scorer leaves `passed` unset for an incomplete attempt.
pub fn decide(
    kind: TemplateKind,
    passing_score: Option<u8>,
    score: &Score,
    state: &LockedPipeline<'_>,
) -> Option<Progression> {
    passing_score?;
    if kind == TemplateKind::Disc {
        return None;
    }
    Some(match score.passed {
        None => Progression::Incomplete,
        Some(_) if score.knockout_flagged => Progression::Knockout,
        Some(false) => Progression::NotPassed,
        Some(true) if state.latest_transition != state.invited_transition => Progression::StageLeft,
        Some(true)
            if state.target_archived
                || state.target_category != "active"
                || state.target_position <= state.current_position =>
        {
            Progression::TargetUnavailable
        }
        Some(true) if state.job_status != JobStatus::Open => Progression::JobNotOpen,
        Some(true) if state.held => Progression::Held,
        Some(true) => Progression::Advanced(state.target),
    })
}
