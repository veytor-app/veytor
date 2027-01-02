//! Typed identifiers (ADR 0003 §1). Each is a distinct newtype over a UUID, so an ID of one kind
//! can never be passed where another kind is expected.

use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! typed_ids {
    ($($(#[$doc:meta])* $name:ident;)*) => {$(
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            /// A new random (version 4) ID.
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }

            pub fn from_uuid(uuid: Uuid) -> Self {
                Self(uuid)
            }

            pub fn as_uuid(self) -> Uuid {
                self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::Display::fmt(&self.0, f)
            }
        }
    )*};
}

impl From<Uuid> for StageAutomationRunId {
    fn from(uuid: Uuid) -> Self {
        Self::from_uuid(uuid)
    }
}

typed_ids! {
    /// A group of applications suspected to be spam, waiting for a person's review.
    SpamClusterId;
    /// The stored SimHash of one application's resume.
    ResumeFingerprintId;
    /// A user's connection to a calendar provider.
    CalendarConnectionId;
    /// A pool of interviewers of one business unit.
    InterviewerPoolId;
    /// The invitation and credential to book one interview.
    SchedulingLinkId;
    /// A booked interview.
    ScheduledEventId;
    /// An interview with its transcript and recording: an uploaded human interview, or one AI
    /// interview invitation with its attempts.
    InterviewId;
    /// One practice or official attempt of an AI interview.
    InterviewAttemptId;
    /// One question or answer of an attempt.
    InterviewTurnId;
    /// One upload of the migration importer.
    ImportBatchId;
    /// One record of an uploaded file.
    ImportRowId;
    /// One reminder message of a booked interview.
    ScheduledEventReminderId;
    /// An offer of employment to the candidate of one application.
    JobOfferId;
    /// One approver's row for one submitted revision of an offer.
    OfferApprovalId;
    /// One row of the offers' email outbox.
    OfferEmailId;
    /// One staff share of an offer or an onboarding checklist.
    LinkShareGrantId;
    /// A candidate's digital onboarding checklist.
    OnboardingChecklistId;
    /// One document of an onboarding checklist.
    OnboardingDocumentId;
    /// One one-time code challenge.
    IdentityChallengeId;
    /// The searchable profile of one candidate in the talent pool.
    TalentProfileId;
    /// One automatic rediscovery run of a job.
    TalentRediscoveryRunId;
    /// A candidate that a rediscovery run suggests for a job.
    RediscoverySuggestionId;
    /// A row of the registry of dedicated vector indexes.
    TalentHnswIndexId;
    /// A gate decision that `/mcp` proposed and a person has to confirm.
    McpGateProposalId;
    /// A webhook endpoint of one organization.
    WebhookEndpointId;
    /// One outbox event: the `id` of a webhook payload.
    WebhookEventId;
    /// One event for one endpoint: `X-Veytor-Delivery`.
    WebhookDeliveryId;
    /// An organization: the tenant.
    OrganizationId;
    /// A business unit of one organization.
    BusinessUnitId;
    /// A user account, which belongs to exactly one organization.
    UserId;
    /// An API key.
    ApiKeyId;
    /// An invitation.
    InvitationId;
    /// A browser session.
    SessionId;
    /// A candidate record, owned by one business unit. Not PII.
    CandidateId;
    /// A document of a candidate, such as a resume.
    CandidateDocumentId;
    /// One parse of one candidate document.
    ResumeParseId;
    /// The current fit evaluation of one application.
    FitEvaluationId;
    /// One explanation of a fit evaluation.
    FitExplanationId;
    /// One message received by inbound email.
    InboundEmailReceiptId;
    /// One submission of the public application form.
    ApplicationSubmissionId;
    /// A referral link of one user to one job.
    ReferralLinkId;
    /// One row of the consent ledger (`privacy_consents`): a grant, a withdrawal, or an expiry.
    ConsentId;
    /// One row of the compliance audit trail (`audit_logs`).
    AuditLogId;
    /// One entry of the hash-chained AI audit log (`ai_scoring_audit_logs`), and its payload.
    AiAuditEntryId;
    /// A magic link that opens the privacy portal for one candidate.
    PortalLinkId;
    /// A candidate's privacy portal session.
    PortalSessionId;
    /// A job (requisition), owned by one business unit.
    JobId;
    /// A candidate on a job's Sourced list.
    JobProspectId;
    /// A job's outreach sequence.
    OutreachSequenceId;
    /// A step within a sequence.
    OutreachStepId;
    /// One opening (an approved head) of a job.
    JobOpeningId;
    /// A messaging channel account of one organization (a WhatsApp or SMS provider account).
    ChannelAccountId;
    /// The screening questions of one job.
    ScreeningQuestionSetId;
    /// One submission of a job for approval, and its decision.
    JobApprovalId;
    /// A pipeline stage of one job.
    PipelineStageId;
    /// A candidate's application to one job.
    ApplicationId;
    /// One immutable transition in an application's stage history.
    #[derive(sqlx::Type)]
    #[sqlx(transparent)]
    StageTransitionId;
    /// One run of a stage-entry automation, for one recipient.
    StageAutomationRunId;
    /// One immutable block-document revision of a business unit's career site.
    CareerSiteRevisionId;
    /// The scorecard template for one job stage.
    ScorecardTemplateId;
    AssessmentTemplateId;
    AssessmentSubmissionId;
    AssessmentQuestionId;
    AssessmentOptionId;
    /// One requested or submitted scorecard of an application stage.
    ScorecardSubmissionId;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_and_serialize_as_plain_uuids() {
        let uuid = Uuid::new_v4();
        let id = UserId::from_uuid(uuid);
        assert_eq!(id.as_uuid(), uuid);
        assert_eq!(id.to_string(), uuid.to_string());
        assert_eq!(serde_json::to_string(&id).unwrap(), format!("\"{uuid}\""));
        assert_ne!(OrganizationId::new(), OrganizationId::new());
    }
}
