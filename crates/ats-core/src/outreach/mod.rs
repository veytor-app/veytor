//! Outbound sourcing sequences (`docs/specs/outbound-sourcing-sequences.md`).

pub mod calendar;

pub mod keys;
pub mod render;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::ids::OutreachStepId;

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
