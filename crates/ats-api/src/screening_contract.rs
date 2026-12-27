//! The wire types of screening sessions (async screening spec §7.5).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::error::ProblemDetails;

/// One channel of the job's Country Pack, and why it cannot be used when it cannot.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ScreeningChannel {
    /// `whatsapp`, `sms`, or `email`.
    pub channel: &'static str,
    pub available: bool,
    /// `not_configured`, `no_address`, `suppressed`, `address_busy`, or `unavailable`.
    #[schema(value_type = Option<String>)]
    pub reason: Option<&'static str>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ScreeningChannelList {
    /// In the Country Pack's order.
    pub items: Vec<ScreeningChannel>,
}

/// `409` of a start: no channel, an open session, or no configuration.
#[derive(Serialize, ToSchema)]
pub struct ScreeningStartConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    /// The reason per kind tried, only on `messaging-channel-unavailable`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub channels: Option<Vec<ScreeningChannel>>,
    /// The open session, only on `screening-session-active`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub session_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StartScreening {
    /// Absent: the first channel of the pack that can be used.
    #[serde(default)]
    pub channel: Option<String>,
    /// Required `true` for `whatsapp` and `sms`.
    #[serde(default)]
    pub contact_attestation: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmScreeningRecipient {
    #[serde(default)]
    pub confirmation: Option<bool>,
}

/// A user or an API key.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ScreeningActor {
    /// `user` or `api_key`.
    pub kind: String,
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ScreeningConfirmation {
    pub by: ScreeningActor,
    #[schema(format = "date-time")]
    pub at: String,
}

#[derive(Serialize, ToSchema)]
pub struct ScreeningSessionSummary {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: Uuid,
    pub channel: String,
    pub status: String,
    pub end_reason: Option<String>,
    /// The recipient's contact was corrected: every content field is null.
    pub recipient_unverified: bool,
    pub recipient_confirmed: Option<ScreeningConfirmation>,
    /// `granted`, `declined`, or `pending`.
    pub ai_review: String,
    pub ai_review_refusal: Option<String>,
    pub locale: String,
    pub started_by: ScreeningActor,
    #[schema(format = "date-time")]
    pub started_at: String,
    #[schema(format = "date-time")]
    pub ended_at: Option<String>,
    /// Null until a question is scored. Advisory.
    pub overall_score: Option<i32>,
    pub overall_score_sender_unverified: bool,
}

#[derive(Serialize, ToSchema)]
pub struct ScreeningSessionList {
    /// Newest first.
    pub items: Vec<ScreeningSessionSummary>,
}

/// The score of one question's answer.
#[derive(Serialize, ToSchema)]
pub struct ScreeningScore {
    pub status: String,
    pub reason: Option<String>,
    pub score: Option<i32>,
    #[schema(value_type = Vec<Object>)]
    pub criteria_results: Vec<Value>,
    pub vague: bool,
    pub sender_unverified: bool,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct ScreeningSessionCriterion {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub text: String,
}

/// A question as it was at the start.
#[derive(Serialize, ToSchema)]
pub struct ScreeningSessionQuestion {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub text: String,
    pub criteria: Vec<ScreeningSessionCriterion>,
    pub follow_up: Option<String>,
    pub score: Option<ScreeningScore>,
}

#[derive(Serialize, ToSchema)]
pub struct ScreeningAudio {
    pub seconds: i32,
    pub bytes: i64,
}

#[derive(Serialize, ToSchema)]
pub struct ScreeningTimelineEntry {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub direction: String,
    /// Outbound: `opening`, `question`, `follow_up`, `resume`, `closing`, `opt_out_ack`,
    /// `consent_ack`, `text_only`. Inbound: `choice`, `answer`, `follow_up_answer`,
    /// `resume_reply`, `opt_out`, `ignored`.
    pub role: String,
    pub turn: i32,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub question_id: Option<Uuid>,
    pub content_kind: String,
    /// Null for candidate text the caller may not see, and when `recipient_unverified`.
    pub body: Option<String>,
    #[schema(value_type = Option<std::collections::BTreeMap<String, serde_json::Value>>)]
    pub template: Option<Value>,
    pub delivery_status: Option<String>,
    pub outcome_code: Option<String>,
    pub sender_unverified: bool,
    pub audio: Option<ScreeningAudio>,
    pub transcript: Option<String>,
    pub transcript_status: Option<String>,
    #[schema(format = "date-time")]
    pub at: String,
}

#[derive(Serialize, ToSchema)]
pub struct ScreeningSessionBody {
    #[serde(flatten)]
    pub summary: ScreeningSessionSummary,
    pub questions: Vec<ScreeningSessionQuestion>,
    pub timeline: Vec<ScreeningTimelineEntry>,
}

/// A notice on the candidate's screening page.
#[derive(Serialize, ToSchema)]
pub struct ScreeningPageNotice {
    /// `privacy`, `ai_scoring`, or `interview_recording`.
    pub kind: String,
    pub version: u32,
    /// Markdown, in the session's locale.
    pub text: String,
}

/// What the holder of a screening link reads. It names no candidate, question, or ID.
#[derive(Serialize, ToSchema)]
pub struct CurrentScreening {
    pub organization_name: String,
    pub job_title: String,
    /// `en-US` or `pt-BR`.
    pub locale: String,
    pub channel: String,
    /// False once the screening has ended.
    pub open: bool,
    /// `pending`, `granted`, or `declined`.
    pub ai_review: String,
    /// `number_unverified`, when a choice of AI review could not be recorded.
    #[schema(required)]
    pub ai_review_refusal: Option<String>,
    pub notices: Vec<ScreeningPageNotice>,
    pub privacy_portal_url: String,
    #[schema(required)]
    pub privacy_contact_email: Option<String>,
}
