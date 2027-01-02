//! Interviews of applications: an uploaded human interview with its transcript and recording, or
//! one AI interview invitation with its attempts (interviews spec §5; ADR 0026).

use serde::{Deserialize, Serialize};

/// How an interview was held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InterviewKind {
    AiAutonomousVoice,
    HumanWithAiCopilot,
}

/// Where an interview stands (spec §6.1). `purged` means the content is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InterviewStatus {
    AwaitingSpeakers,
    Ready,
    Invited,
    InProgress,
    Completed,
    Incomplete,
    OptedOut,
    Expired,
    Cancelled,
    Purged,
}

/// The role staff give to one speaker label of an uploaded transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpeakerRole {
    Candidate,
    Interviewer,
    Other,
}

/// Who said a segment of a transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    Candidate,
    Interviewer,
    InterviewerAi,
    Other,
}

impl From<SpeakerRole> for Speaker {
    fn from(role: SpeakerRole) -> Self {
        match role {
            SpeakerRole::Candidate => Self::Candidate,
            SpeakerRole::Interviewer => Self::Interviewer,
            SpeakerRole::Other => Self::Other,
        }
    }
}

/// One segment of a transcript, as stored in `transcript_segments_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct Segment {
    /// Unique within one interview's transcript, from 1.
    #[schema(minimum = 1)]
    pub segment_id: u32,
    pub speaker: Speaker,
    pub start_ms: u32,
    pub end_ms: u32,
    pub text: String,
}

pub mod access;
pub mod export_link;
pub mod privacy;
pub mod recording;
pub mod room;
pub mod search;
pub mod speakers;
pub mod synthesis;
pub mod transcripts;
pub mod webvtt;
