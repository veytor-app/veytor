//! The bodies of the recorded interview operations (interviews spec §7.2 and §7.3).

use crate::routes::portal::ConsentStatusBody;
use ats_core::interviews::{InterviewKind, InterviewStatus, Segment, SpeakerRole};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// The bytes of a recording in MP4 or WebM format.
#[derive(ToSchema)]
#[schema(value_type = String, format = Binary)]
pub struct RecordingBytes(pub Vec<u8>);

/// The multipart body of a transcript upload.
#[derive(ToSchema)]
pub struct CopilotInterviewUpload {
    #[schema(format = "uuid")]
    pub stage_id: String,
    /// Who conducted the interview. A panelist names themselves.
    #[schema(format = "uuid")]
    pub interviewer_user_id: String,
    /// A WebVTT file, at most 5 MiB.
    #[schema(value_type = String, format = Binary, content_media_type = "text/vtt")]
    pub transcript: Vec<u8>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SpeakerAssignment {
    pub label: String,
    pub role: SpeakerRole,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SpeakersInput {
    /// One role for every label of the transcript, at least one of them `candidate`.
    #[schema(min_items = 1, max_items = 10)]
    pub roles: Vec<SpeakerAssignment>,
}

#[derive(Serialize, ToSchema)]
pub struct SpeakerLabel {
    pub label: String,
    /// Null until the roles are set.
    #[schema(required = true)]
    pub role: Option<SpeakerRole>,
}

#[derive(Serialize, ToSchema)]
pub struct Interviewer {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub struct Recording {
    /// `video/mp4`, `video/webm`, or `audio/webm`.
    pub content_type: String,
    pub size_bytes: u64,
}

pub use ats_core::extensions::interviewer::InterviewAttempts;

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SynthesisStatus {
    Pending,
    Completed,
    Failed,
    SkippedNoConsent,
    DiscardedConsentChanged,
}

#[derive(Serialize, ToSchema)]
pub struct SynthesisRef {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub status: SynthesisStatus,
}

#[derive(Serialize, ToSchema)]
pub struct Interview {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub stage_id: Uuid,
    pub kind: InterviewKind,
    pub status: InterviewStatus,
    /// `en-US` or `pt-BR`.
    pub locale: String,
    #[schema(required = true)]
    pub interviewer: Option<Interviewer>,
    pub speaker_labels: Vec<SpeakerLabel>,
    #[schema(required = true)]
    pub duration_ms: Option<u32>,
    pub has_transcript: bool,
    #[schema(required = true)]
    pub recording: Option<Recording>,
    /// Null for an uploaded interview.
    #[schema(required = true)]
    pub attempts: Option<InterviewAttempts>,
    #[schema(required = true, format = DateTime)]
    pub expires_at: Option<String>,
    #[schema(required = true, format = DateTime)]
    pub opted_out_at: Option<String>,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(required = true, format = DateTime)]
    pub completed_at: Option<String>,
    #[schema(required = true)]
    pub synthesis: Option<SynthesisRef>,
}

#[derive(Serialize, ToSchema)]
pub struct InterviewSummary {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub stage_id: Uuid,
    pub kind: InterviewKind,
    pub status: InterviewStatus,
    #[schema(required = true)]
    pub interviewer: Option<Interviewer>,
    #[schema(required = true)]
    pub duration_ms: Option<u32>,
    pub has_transcript: bool,
    pub has_recording: bool,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(required = true, format = DateTime)]
    pub completed_at: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct InterviewList {
    /// Newest first.
    pub items: Vec<InterviewSummary>,
    /// The state of the candidate's `interview_recording` consent at the time of the request.
    pub consent: ConsentStatusBody,
}

#[derive(Serialize, ToSchema)]
pub struct Transcript {
    /// The whole transcript, in order.
    pub segments: Vec<Segment>,
    /// The `segment_id`s that contain every word of `q`, in transcript order. Empty without `q`.
    pub matches: Vec<u32>,
}

/// A second invitation for the same application identifies its existing interview.
#[derive(Serialize, ToSchema)]
pub struct InterviewAlreadyOpen<'a> {
    #[serde(flatten)]
    pub problem: crate::error::ProblemDetails<'a>,
    #[schema(value_type = String, format = "uuid")]
    pub interview_id: Uuid,
}

/// A duplicate names the existing interview. Other conflicts carry ordinary Problem Details.
pub struct InvitationConflict;

impl utoipa::PartialSchema for InvitationConflict {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::{Ref, schema::AnyOfBuilder};
        AnyOfBuilder::new()
            .item(Ref::from_schema_name("InterviewAlreadyOpen"))
            .item(Ref::from_schema_name("ProblemDetails"))
            .into()
    }
}

impl utoipa::ToSchema for InvitationConflict {
    fn schemas(
        schemas: &mut Vec<(
            String,
            utoipa::openapi::RefOr<utoipa::openapi::schema::Schema>,
        )>,
    ) {
        schemas.push((
            "InterviewAlreadyOpen".to_owned(),
            <InterviewAlreadyOpen<'_> as utoipa::PartialSchema>::schema(),
        ));
    }
}
