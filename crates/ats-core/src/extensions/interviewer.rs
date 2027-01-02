//! The shared interview room contract (ADR 0026 A5–A6).
use crate::auth::sessions::StaffPrincipal;
use crate::ids::{ApplicationId, BusinessUnitId, InterviewAttemptId, InterviewId};
use crate::interviews::{
    InterviewStatus,
    room::{OptOutNotice, RoomLink},
    transcripts::Metadata,
};
use crate::storage::{BoxFuture, ObjectStream};
use serde::{Deserialize, Serialize};
use std::{fmt, time::Duration};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Invitation {
    #[schema(value_type=String, format="uuid")]
    pub stage_id: Uuid,
    #[serde(default = "default_count")]
    #[schema(minimum = 3, maximum = 8, default = 5)]
    pub question_count: u8,
    #[serde(default = "default_days")]
    #[schema(minimum = 1, maximum = 14, default = 7)]
    pub expires_in_days: u8,
    #[schema(pattern = "^(en-US|pt-BR)$")]
    pub locale: Option<String>,
}

fn default_count() -> u8 {
    5
}
fn default_days() -> u8 {
    7
}

#[derive(Serialize, ToSchema)]
pub struct AttemptHistory {
    pub items: Vec<AttemptSummary>,
}

#[derive(Serialize, ToSchema)]
pub struct AttemptSummary {
    #[schema(value_type=String, format="uuid")]
    pub id: Uuid,
    pub mode: AttemptMode,
    pub number: u16,
    pub status: AttemptStatus,
    #[schema(format=DateTime)]
    pub started_at: String,
    #[schema(format=DateTime)]
    pub deadline_at: String,
    #[schema(required=true, format=DateTime)]
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttemptMode {
    Practice,
    Official,
}

impl AttemptMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Practice => "practice",
            Self::Official => "official",
        }
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
    InProgress,
    Completed,
    EndedByCandidate,
    TimedOut,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    Question,
    FollowUp,
}

#[derive(Serialize, ToSchema)]
pub struct Question {
    #[schema(value_type=String, format="uuid")]
    pub question_id: Uuid,
    pub kind: QuestionKind,
    pub text: String,
}

#[derive(Serialize, ToSchema)]
pub struct Attempt {
    #[schema(value_type=String, format="uuid")]
    pub id: Uuid,
    pub mode: AttemptMode,
    pub number: u16,
    pub status: AttemptStatus,
    #[schema(format=DateTime)]
    pub started_at: String,
    #[schema(format=DateTime)]
    pub deadline_at: String,
    #[schema(format=DateTime)]
    pub server_now: String,
    #[schema(required = true)]
    pub question: Option<Question>,
    pub answered: u16,
    pub total: u16,
}

#[derive(Serialize, ToSchema)]
pub struct RoomNotice {
    pub version: u32,
    pub sha256: String,
    pub text: String,
}

#[derive(Serialize, ToSchema)]
pub struct RoomNotices {
    pub privacy: RoomNotice,
    pub interview_recording: RoomNotice,
    pub ai_disclosure: RoomNotice,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RoomConsent {
    Active,
    None,
}

#[derive(Serialize, ToSchema)]
pub struct InterviewAttempts {
    pub practice_used: u16,
    pub official_used: u16,
    pub max_practice: u16,
    pub max_official: u16,
}

#[derive(Serialize, ToSchema)]
pub struct InterviewRoom {
    pub organization_name: String,
    pub job_title: String,
    pub locale: String,
    pub status: InterviewStatus,
    pub notices: RoomNotices,
    pub consent: RoomConsent,
    pub attempts: InterviewAttempts,
    #[schema(required = true)]
    pub current_attempt: Option<Attempt>,
    #[schema(format=DateTime)]
    pub expires_at: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConsentInput {
    pub notice_version: u32,
    pub notice_sha256: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StartAttempt {
    pub mode: AttemptMode,
}

#[derive(Serialize, ToSchema)]
pub struct Answer {
    pub heard: String,
    #[schema(required = true)]
    pub next: Option<Question>,
    pub attempt: Attempt,
}

#[derive(Serialize, ToSchema)]
pub struct OptOut {
    pub status: OptedOut,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OptedOut {
    OptedOut,
}

/// The caller has already checked the staff permission for this unit.
pub enum StaffOperation {
    Invite(ApplicationId, Invitation),
    Resend(InterviewId),
    Cancel(InterviewId),
    Attempts(InterviewId),
}

pub enum StaffResult {
    Interview(Box<Metadata>),
    Attempts(AttemptHistory),
}

/// What one authenticated room request asks for.
pub enum RoomOperation {
    Open,
    Consent(ConsentInput),
    OptOut,
    Start(StartAttempt),
    Answer(InterviewAttemptId, AnswerClip),
    End(InterviewAttemptId),
    Recording(InterviewAttemptId, RecordingUpload),
}

/// A whole-attempt recording, still arriving from the client.
pub struct RecordingUpload {
    pub content_type: String,
    /// The most bytes the provider may store; pass it to `ObjectStore::put_stream`.
    pub limit: u64,
    pub body: ObjectStream<'static>,
}

pub struct AnswerClip {
    /// Server time at multipart completion, before admission or lock waits (ADR 0026 A6).
    pub received_at: jiff::Timestamp,
    pub client_turn_id: Uuid,
    pub question_id: Uuid,
    pub start_ms: u32,
    pub end_ms: u32,
    pub audio: Upload,
}

pub struct Upload {
    pub content_type: String,
    pub bytes: Vec<u8>,
}

pub enum RoomResult {
    Open(Box<InterviewRoom>),
    Granted,
    OptedOut(OptOut),
    Attempt(Attempt),
    Answer(Answer),
    Recorded,
}

#[derive(Debug, Clone)]
pub enum Error {
    Disabled,
    InvalidToken,
    NotFound,
    AlreadyOpen(InterviewId),
    Anonymized,
    NoEmail,
    NoticeChanged,
    ConsentRequired,
    StateConflict,
    AttemptsExhausted {
        mode: AttemptMode,
        limit: u16,
    },
    AttemptInProgress(InterviewAttemptId),
    TimeOver,
    /// The same client turn still has a live claim.
    TurnClaimed(Duration),
    /// Temporary provider failure or exhausted turn capacity.
    RetryableUnavailable(Duration),
    RateLimited(Duration),
    TooLarge,
    UnsupportedMedia,
    InvalidMedia(&'static str),
    Unavailable,
}

pub trait AiInterviewer: fmt::Debug + Send + Sync {
    /// Reject disabled requests before parsing a body or reading a link.
    fn available(&self) -> bool;
    fn staff<'a>(
        &'a self,
        principal: &'a StaffPrincipal,
        unit: BusinessUnitId,
        operation: StaffOperation,
    ) -> BoxFuture<'a, Result<StaffResult, Error>>;
    /// The link is already verified and both rate limits are already counted.
    fn room<'a>(
        &'a self,
        link: RoomLink,
        operation: RoomOperation,
    ) -> BoxFuture<'a, Result<RoomResult, Error>>;
    /// Tells the inviter that the candidate asked for a human interview. The job queue retries
    /// an error.
    fn deliver_opt_out<'a>(&'a self, notice: OptOutNotice) -> BoxFuture<'a, Result<(), Error>>;
}

#[derive(Debug)]
pub struct CommunityInterviewer;

impl AiInterviewer for CommunityInterviewer {
    fn available(&self) -> bool {
        false
    }
    fn staff<'a>(
        &'a self,
        _: &'a StaffPrincipal,
        _: BusinessUnitId,
        _: StaffOperation,
    ) -> BoxFuture<'a, Result<StaffResult, Error>> {
        Box::pin(async { Err(Error::Disabled) })
    }
    fn room<'a>(
        &'a self,
        _: RoomLink,
        _: RoomOperation,
    ) -> BoxFuture<'a, Result<RoomResult, Error>> {
        Box::pin(async { Err(Error::Disabled) })
    }
    fn deliver_opt_out<'a>(&'a self, _: OptOutNotice) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async { Err(Error::Disabled) })
    }
}
