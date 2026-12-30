//! Enrollment checks and staff timelines (outbound sourcing §7.4).
use crate::error::ProblemDetails;
use ats_core::{
    ids::{
        CandidateId, JobId, JobProspectId, OutreachEnrollmentId, OutreachMessageId,
        OutreachSequenceId, UserId,
    },
    outreach::{
        EndReason, EnrollmentStatus, MessageChannel, MessageDirection, MessageStatus, OutcomeCode,
        render::{FactUse, MissingFact},
    },
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EnrollRequest {
    #[schema(value_type = String, format = "uuid")]
    pub sequence_id: OutreachSequenceId,
    pub timezone: Option<String>,
    /// Must be true when a step uses WhatsApp or SMS.
    pub contact_attestation: Option<bool>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecipientReason {
    OptedOut,
    Unavailable,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelReason {
    NoAddress,
    Suppressed,
    NoChannelAccount,
    EnrolledElsewhere,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RecipientAvailability {
    pub available: bool,
    #[schema(required = true)]
    pub reason: Option<RecipientReason>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ChannelAvailability {
    pub available: bool,
    #[schema(required = true)]
    pub reason: Option<ChannelReason>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EnrollmentCheck {
    pub recipient: RecipientAvailability,
    #[schema(required = true)]
    pub email: Option<ChannelAvailability>,
    #[schema(required = true)]
    pub phone: Option<ChannelAvailability>,
    pub missing_facts: Vec<MissingFact>,
    pub recipient_timezone: String,
    pub recipient_country: String,
    #[schema(format = "date-time", required = true)]
    pub first_send_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EnrollmentSequence {
    #[schema(value_type = String, format = "uuid")]
    pub id: OutreachSequenceId,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EnrollmentSender {
    #[schema(value_type = String, format = "uuid")]
    pub user_id: UserId,
    pub display_name: String,
}

/// Staff response for an enrollment end reason. Unit readers see the generic reason for hidden stops.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentEndReasonResponse {
    AllStepsSent,
    Cancelled,
    AddedToPipeline,
    JobNotOpen,
    RecipientChanged,
    SenderRevoked,
    OptedOutElsewhere,
    LinkKeyRevoked,
    CandidateErased,
    RecipientUnavailable,
}

impl From<EndReason> for EnrollmentEndReasonResponse {
    fn from(reason: EndReason) -> Self {
        match reason {
            EndReason::AllStepsSent => Self::AllStepsSent,
            EndReason::Cancelled => Self::Cancelled,
            EndReason::AddedToPipeline => Self::AddedToPipeline,
            EndReason::JobNotOpen => Self::JobNotOpen,
            EndReason::RecipientChanged => Self::RecipientChanged,
            EndReason::SenderRevoked => Self::SenderRevoked,
            EndReason::OptedOutElsewhere => Self::OptedOutElsewhere,
            EndReason::LinkKeyRevoked => Self::LinkKeyRevoked,
            EndReason::CandidateErased => Self::CandidateErased,
        }
    }
}

/// Staff response for a timeline outcome. Unit readers see the generic reason for hidden stops.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageOutcomeCodeResponse {
    SendFailed,
    HardBounce,
    MissingFact,
    NoChannelAccount,
    Suppressed,
    OptedOut,
    OptedOutElsewhere,
    AddressBusy,
    Replied,
    Bounced,
    Unsubscribed,
    CancelledByStaff,
    AddedToPipeline,
    JobNotOpen,
    RecipientChanged,
    SenderRevoked,
    GuardrailBlock,
    NoticeNotGiven,
    TemplateUnchecked,
    LinkKeyRevoked,
    CandidateErased,
    RecipientUnavailable,
}

impl From<OutcomeCode> for MessageOutcomeCodeResponse {
    fn from(reason: OutcomeCode) -> Self {
        match reason {
            OutcomeCode::SendFailed => Self::SendFailed,
            OutcomeCode::HardBounce => Self::HardBounce,
            OutcomeCode::MissingFact => Self::MissingFact,
            OutcomeCode::NoChannelAccount => Self::NoChannelAccount,
            OutcomeCode::Suppressed => Self::Suppressed,
            OutcomeCode::OptedOut => Self::OptedOut,
            OutcomeCode::OptedOutElsewhere => Self::OptedOutElsewhere,
            OutcomeCode::AddressBusy => Self::AddressBusy,
            OutcomeCode::Replied => Self::Replied,
            OutcomeCode::Bounced => Self::Bounced,
            OutcomeCode::Unsubscribed => Self::Unsubscribed,
            OutcomeCode::CancelledByStaff => Self::CancelledByStaff,
            OutcomeCode::AddedToPipeline => Self::AddedToPipeline,
            OutcomeCode::JobNotOpen => Self::JobNotOpen,
            OutcomeCode::RecipientChanged => Self::RecipientChanged,
            OutcomeCode::SenderRevoked => Self::SenderRevoked,
            OutcomeCode::GuardrailBlock => Self::GuardrailBlock,
            OutcomeCode::NoticeNotGiven => Self::NoticeNotGiven,
            OutcomeCode::TemplateUnchecked => Self::TemplateUnchecked,
            OutcomeCode::LinkKeyRevoked => Self::LinkKeyRevoked,
            OutcomeCode::CandidateErased => Self::CandidateErased,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OutreachEnrollment {
    #[schema(value_type = String, format = "uuid")]
    pub id: OutreachEnrollmentId,
    #[schema(value_type = String, format = "uuid")]
    pub prospect_id: JobProspectId,
    #[schema(value_type = String, format = "uuid")]
    pub candidate_id: CandidateId,
    #[schema(value_type = String, format = "uuid")]
    pub job_id: JobId,
    pub sequence: EnrollmentSequence,
    pub status: EnrollmentStatus,
    #[schema(required = true)]
    pub end_reason: Option<EnrollmentEndReasonResponse>,
    #[schema(required = true)]
    pub reply_channel: Option<MessageChannel>,
    #[schema(format = "date-time", required = true)]
    pub replied_at: Option<String>,
    pub recipient_timezone: String,
    pub recipient_country: String,
    pub sender: EnrollmentSender,
    #[schema(format = "date-time")]
    pub enrolled_at: String,
    #[schema(format = "date-time", required = true)]
    pub ended_at: Option<String>,
    pub timeline: Vec<OutreachTimelineEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OutreachTimelineEntry {
    #[schema(value_type = String, format = "uuid")]
    pub id: OutreachMessageId,
    pub direction: MessageDirection,
    /// True only for an inbound email from a different address than the enrollment destination.
    pub sender_differs: bool,
    #[schema(required = true)]
    pub step_index: Option<i16>,
    pub channel: MessageChannel,
    pub status: MessageStatus,
    #[schema(required = true)]
    pub outcome_code: Option<MessageOutcomeCodeResponse>,
    #[schema(format = "date-time", required = true)]
    pub earliest_at: Option<String>,
    #[schema(format = "date-time", required = true)]
    pub send_at: Option<String>,
    #[schema(format = "date-time", required = true)]
    pub sent_at: Option<String>,
    #[schema(format = "date-time", required = true)]
    pub received_at: Option<String>,
    #[schema(required = true)]
    pub subject: Option<String>,
    #[schema(required = true)]
    pub body: Option<String>,
    #[schema(required = true)]
    pub facts_used: Option<Vec<FactUse>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OutreachEnrollmentList {
    pub items: Vec<OutreachEnrollment>,
}

#[derive(Serialize, ToSchema)]
pub struct RecipientUnavailable<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    #[serde(flatten)]
    pub check: EnrollmentCheck,
}

#[derive(Serialize, ToSchema)]
pub struct EnrollmentMissingFacts<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub missing_facts: Option<Vec<MissingFact>>,
}

#[derive(Serialize, ToSchema)]
pub struct ActiveEnrollment<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    #[schema(value_type = String, format = "uuid")]
    pub enrollment_id: OutreachEnrollmentId,
}

/// The check fields accompany outreach-recipient-unavailable. Only
/// outreach-enrollment-active carries the existing enrollment ID.
#[derive(Serialize, ToSchema)]
pub struct EnrollmentConflict<'a> {
    #[serde(flatten)]
    pub problem: ProblemDetails<'a>,
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub enrollment_id: Option<OutreachEnrollmentId>,
    #[schema(nullable = false)]
    pub recipient: Option<RecipientAvailability>,
    pub email: Option<ChannelAvailability>,
    pub phone: Option<ChannelAvailability>,
    #[schema(nullable = false)]
    pub missing_facts: Option<Vec<MissingFact>>,
    #[schema(nullable = false)]
    pub recipient_timezone: Option<String>,
    #[schema(nullable = false)]
    pub recipient_country: Option<String>,
    #[schema(format = "date-time")]
    pub first_send_at: Option<String>,
}

/// A fixed, synthetic example for consumers. Never registered as a route.
pub fn fixture() -> (EnrollmentCheck, OutreachEnrollment) {
    use ats_core::{
        country_packs::{CountryCode, CountryPackRegistry},
        outreach::{
            calendar::next_send_time,
            render::{Facts, render},
        },
        scheduling::tz::zone,
    };
    use uuid::Uuid;

    let country = CountryCode::parse("US").unwrap();
    let timezone = zone("America/New_York").unwrap();
    let earliest = "2027-01-04T12:00:00Z".parse().unwrap();
    let send_at = next_send_time(
        earliest,
        &timezone,
        CountryPackRegistry::business_calendar(country),
    )
    .to_string();
    let rendered = render(
        "Hello {first_name}",
        &Facts {
            full_name: "Ada Example",
            ..Default::default()
        },
    )
    .unwrap();
    let check = EnrollmentCheck {
        recipient: RecipientAvailability {
            available: true,
            reason: None,
        },
        email: Some(ChannelAvailability {
            available: true,
            reason: None,
        }),
        phone: None,
        missing_facts: Vec::new(),
        recipient_timezone: timezone.name().to_owned(),
        recipient_country: country.as_str().to_owned(),
        first_send_at: Some(send_at.clone()),
    };
    let enrollment = OutreachEnrollment {
        id: OutreachEnrollmentId::from_uuid(Uuid::from_u128(1)),
        prospect_id: JobProspectId::from_uuid(Uuid::from_u128(2)),
        candidate_id: CandidateId::from_uuid(Uuid::from_u128(3)),
        job_id: JobId::from_uuid(Uuid::from_u128(4)),
        sequence: EnrollmentSequence {
            id: OutreachSequenceId::from_uuid(Uuid::from_u128(5)),
            name: "Introduction".into(),
        },
        status: EnrollmentStatus::Active,
        end_reason: None,
        reply_channel: None,
        replied_at: None,
        recipient_country: check.recipient_country.clone(),
        recipient_timezone: check.recipient_timezone.clone(),
        sender: EnrollmentSender {
            user_id: UserId::from_uuid(Uuid::from_u128(6)),
            display_name: "Sam Example".into(),
        },
        enrolled_at: earliest.to_string(),
        ended_at: None,
        timeline: vec![OutreachTimelineEntry {
            id: OutreachMessageId::from_uuid(Uuid::from_u128(7)),
            direction: MessageDirection::Outbound,
            sender_differs: false,
            step_index: Some(0),
            channel: MessageChannel::Email,
            status: MessageStatus::Scheduled,
            outcome_code: None,
            earliest_at: Some(earliest.to_string()),
            send_at: Some(send_at),
            sent_at: None,
            received_at: None,
            subject: Some("Introduction".into()),
            body: rendered.text,
            facts_used: Some(rendered.facts_used),
        }],
    };
    (check, enrollment)
}
