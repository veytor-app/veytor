//! Outbound sourcing sequences (`docs/specs/outbound-sourcing-sequences.md`).

pub mod calendar;

pub mod keys;
pub mod render;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::ids::{
    CandidateId, JobId, JobProspectId, OutreachEnrollmentId, OutreachMessageId, OutreachSequenceId,
    OutreachStepId, UserId,
};
use render::FactUse;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProspectStatus {
    Sourced,
    Added,
    Dismissed,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SequenceStatus {
    Draft,
    Active,
    Archived,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Email,
    Sms,
    Whatsapp,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WhatsAppTemplate {
    pub name: String,
    pub language: String,
    pub parameters: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(default)]
    #[schema(value_type = String, format = "uuid", required = false)]
    pub id: OutreachStepId,
    pub channel: Channel,
    #[schema(maximum = 30)]
    pub wait_days: u8,
    #[schema(min_length = 1, max_length = 200)]
    pub subject: Option<String>,
    #[schema(min_length = 1, max_length = 5000)]
    pub body: Option<String>,
    pub whatsapp_template: Option<WhatsAppTemplate>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LawfulBasis {
    pub basis: String,
    pub citation: String,
    pub pack: String,
    pub version: u32,
}

impl ProspectStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sourced => "sourced",
            Self::Added => "added",
            Self::Dismissed => "dismissed",
        }
    }
}

impl SequenceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Active => "active",
            Self::Archived => "archived",
        }
    }
}

/// Snapshot the exact outreach text the staff member attested to, in the locked
/// candidate's locale. The enrollment and audit event share this value.
pub fn phone_contact_permission(
    candidate: &crate::repo::candidates::Candidate,
    job_country: crate::country_packs::CountryCode,
    user: UserId,
    at: jiff::Timestamp,
) -> serde_json::Value {
    let pack = crate::country_packs::outreach::recipient_pack(candidate.country, job_country);
    let text = pack.contact_attestation(candidate.locale);
    serde_json::json!({
        "basis": "staff_attestation",
        "attested_by": {"kind":"user", "id":user},
        "attested_at": at.to_string(),
        "text": {
            "pack": pack.id,
            "version": 1,
            "sha256": hex::encode(crate::country_packs::privacy::notice_sha256(text)),
            "locale": candidate.locale.as_str(),
        }
    })
}

/// The shorter of thirty days and one calendar month, both measured in UTC.
pub fn notice_deadline(created: jiff::Timestamp) -> jiff::Timestamp {
    use jiff::{ToSpan, tz::TimeZone};
    let utc = created.to_zoned(TimeZone::UTC);
    let month = utc
        .checked_add(1.month())
        .map(|z| z.timestamp())
        .unwrap_or(jiff::Timestamp::MAX);
    let days = utc
        .checked_add(30.days())
        .map(|z| z.timestamp())
        .unwrap_or(jiff::Timestamp::MAX);
    month.min(days)
}

#[cfg(test)]
mod tests {
    #[test]
    fn outreach_notice_deadline_uses_the_shorter_period() {
        for (created, due) in [
            ("2027-01-31T09:00:00Z", "2027-02-28T09:00:00Z"),
            ("2028-01-31T09:00:00Z", "2028-02-29T09:00:00Z"),
            ("2027-07-01T09:00:00Z", "2027-07-31T09:00:00Z"),
        ] {
            assert_eq!(
                super::notice_deadline(created.parse().unwrap()),
                due.parse().unwrap()
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentStatus {
    Active,
    Replied,
    Bounced,
    Unsubscribed,
    Completed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    AllStepsSent,
    Cancelled,
    AddedToPipeline,
    JobNotOpen,
    RecipientChanged,
    SenderRevoked,
    OptedOutElsewhere,
    LinkKeyRevoked,
    CandidateErased,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageDirection {
    Outbound,
    Inbound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageChannel {
    Email,
    Whatsapp,
    Sms,
    Application,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    Scheduled,
    Sending,
    Sent,
    Delivered,
    Failed,
    Skipped,
    Cancelled,
    Received,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeCode {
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
    pub end_reason: Option<EndReason>,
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
    pub outcome_code: Option<OutcomeCode>,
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
