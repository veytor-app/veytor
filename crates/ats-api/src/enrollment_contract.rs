//! Enrollment checks and staff timelines (outbound sourcing §7.4).
use crate::error::ProblemDetails;
use ats_core::{
    ids::{
        CandidateId, JobId, JobProspectId, OutreachEnrollmentId, OutreachMessageId,
        OutreachSequenceId, UserId,
    },
    outreach::{
        EnrollmentStatus, MessageChannel, MessageDirection, MessageStatus, render::MissingFact,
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

pub use ats_core::outreach::{
    EnrollmentSender, EnrollmentSequence, OutreachEnrollment, OutreachEnrollmentList,
    OutreachTimelineEntry,
};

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
